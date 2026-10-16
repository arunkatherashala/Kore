//! Lazy compact side cache for registered base tables (prototype, see docs/P3_COMPACT_REPORT.md).
//!
//! `ColumnData` keeps `Vec<Option<i64>>` / `Vec<Option<f64>>` (16 bytes per cell) and `Vec<Option<String>>`.
//! For a registered base table (same registry idea as `dateaccel`: keyed by the address of the `Arc<DataBlock>`,
//! holding only a `Weak`) a column without NULLs is mirrored once, lazily, as a plain `Vec<i64>` / `Vec<f64>`
//! (8 bytes per cell) and a text column with few distinct values as `u32` codes plus a dictionary. Hot
//! scan kernels (vecexpr.rs filters, fusedagg.rs aggregate/key input) read these when available and fall back to
//! the `Option` path otherwise. Columns that contain a NULL are not mirrored (an optional validity bitmap would be
//! the next step; the prototype measures the no-NULL case, which is every TPC-H column).
//!
//! Registration and invalidation are shared with dateaccel: `dateaccel::arc` calls `register`; DML and re-register
//! build a new `Arc<DataBlock>` (new address, empty cache), old entries are swept lazily.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use kore_core::{ColumnData, DataBlock};
use rayon::prelude::*;

const MIN_ROWS: usize = 4096;
const CH: usize = 32_768;

pub(crate) enum CompactCol {
    I(Vec<i64>),
    F(Vec<f64>),
    /// unlimited dictionary: u32 codes, never NULL
    D(Vec<u32>, Vec<String>),
}

impl CompactCol {
    pub(crate) fn bytes(&self) -> usize {
        match self {
            CompactCol::I(v) => v.len() * 8,
            CompactCol::F(v) => v.len() * 8,
            CompactCol::D(c, d) => c.len() * 4 + d.iter().map(|s| s.len() + 24).sum::<usize>(),
        }
    }
}

type Slot = OnceLock<Option<CompactCol>>;

struct Entry { weak: Weak<DataBlock>, cols: Arc<Vec<Slot>> }

#[derive(Default)]
struct Registry { map: HashMap<usize, Entry>, sweep_at: usize }

static REG: Mutex<Option<Registry>> = Mutex::new(None);
static HITS: AtomicUsize = AtomicUsize::new(0);
static BYTES: AtomicUsize = AtomicUsize::new(0);

/// Number of times a compact column was handed out (testing aid).
pub fn hits() -> usize { HITS.load(Ordering::Relaxed) }
/// Bytes currently attributed to built compact columns (cumulative, includes dropped tables; measurement aid).
pub fn built_bytes() -> usize { BYTES.load(Ordering::Relaxed) }

pub(crate) fn register(a: &Arc<DataBlock>) {
    let eligible = a.columns.iter().any(|c| c.data.len() >= MIN_ROWS && !matches!(c.data, ColumnData::Bool(_)));
    if !eligible { return; }
    let mut g = REG.lock().unwrap();
    let reg = g.get_or_insert_with(|| Registry { map: HashMap::new(), sweep_at: 64 });
    if reg.map.len() >= reg.sweep_at {
        reg.map.retain(|_, e| e.weak.strong_count() > 0);
        reg.sweep_at = (reg.map.len() * 2).max(64);
    }
    let cols = Arc::new((0..a.columns.len()).map(|_| OnceLock::new()).collect::<Vec<Slot>>());
    reg.map.insert(Arc::as_ptr(a) as usize, Entry { weak: Arc::downgrade(a), cols });
}

fn build(cd: &ColumnData) -> Option<CompactCol> {
    match cd {
        ColumnData::Int64(v) => {
            let mut out = vec![0i64; v.len()];
            out.par_chunks_mut(CH).zip(v.par_chunks(CH)).try_for_each(|(o, i)| -> Option<()> {
                for (d, s) in o.iter_mut().zip(i) { *d = (*s)?; }
                Some(())
            })?;
            Some(CompactCol::I(out))
        }
        ColumnData::Float64(v) => {
            let mut out = vec![0f64; v.len()];
            out.par_chunks_mut(CH).zip(v.par_chunks(CH)).try_for_each(|(o, i)| -> Option<()> {
                for (d, s) in o.iter_mut().zip(i) { *d = (*s)?; }
                Some(())
            })?;
            Some(CompactCol::F(out))
        }
        ColumnData::Str(v) => {
            // dictionary only while distinct values stay below a quarter of the rows (else offsets+bytes would be the
            // layout, not implemented in the prototype)
            let limit = (v.len() / 4).max(16);
            let mut map: HashMap<&str, u32> = HashMap::new();
            let mut dict: Vec<String> = Vec::new();
            let mut codes: Vec<u32> = Vec::with_capacity(v.len());
            for s in v {
                let s = s.as_deref()?;
                let next = dict.len() as u32;
                let c = *map.entry(s).or_insert(next);
                if c == next {
                    if dict.len() >= limit { return None; }
                    dict.push(s.to_string());
                }
                codes.push(c);
            }
            Some(CompactCol::D(codes, dict))
        }
        _ => None,
    }
}

/// Compact mirror of column `cd` of `block` (a registered base table, no NULLs), valid for as long as `block` lives.
pub(crate) fn lookup<'a>(block: &'a DataBlock, cd: &ColumnData) -> Option<&'a CompactCol> {
    if crate::testing::no_compact() { return None; }
    if cd.len() < MIN_ROWS || cd.len() != block.num_rows { return None; }
    let cols = {
        let g = REG.lock().unwrap();
        let e = g.as_ref()?.map.get(&(block as *const DataBlock as usize))?;
        if e.weak.strong_count() == 0 { return None; }
        e.cols.clone()
    };
    let idx = block.columns.iter().position(|c| std::ptr::eq(&c.data, cd))?;
    let slot = cols.get(idx)?;
    let r = slot.get_or_init(|| { let r = build(cd); if let Some(c) = &r { BYTES.fetch_add(c.bytes(), Ordering::Relaxed); } r }).as_ref()?;
    HITS.fetch_add(1, Ordering::Relaxed);
    // SAFETY: the slot lives in a `Vec<Slot>` owned by the registry entry (never mutated once initialised, only
    // dropped when the entry is swept). Sweeping requires `weak.strong_count() == 0`, i.e. `block` dead; the caller
    // holds `&'a DataBlock`, so the block (and with it the entry, whose `Weak` also keeps the address reserved) outlives 'a.
    Some(unsafe { &*(r as *const CompactCol) })
}
