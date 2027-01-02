//! Adaptive key index for point lookups on integer columns of registered tables.
//!
//! `WHERE id = 42` or `WHERE id IN (..)` on a big table normally scans the whole column. For a registered base
//! table, the second such lookup on the same BIGINT column builds, once, a sorted index of its non-NULL values
//! (`keys` ascending, each with the ascending list of rows holding it); later lookups binary-search it and touch
//! only the matching rows. The first lookup still scans, so a one-off query never pays for the build.
//!
//! Results are identical to the scan: `=` / `IN` never match NULL, the candidate rows come back in ascending
//! row order (what the scan returns), and any other conjunct of the WHERE clause is evaluated on the candidate
//! rows with the normal vectorised evaluator. Anything outside these shapes (another literal type, NOT IN, a
//! NULL in the list, a non-registered block, too many candidates) returns `None` and the scan runs.
//!
//! `KqlContext::lookup` (BIGINT keys) and `KqlContext::lookup_text` (text keys, `Str` or `StrDict` columns) answer
//! `SELECT <cols> FROM t WHERE key IN (keys)` without SQL; they build the column's index on the first call.
//! Text keys are only indexed for these direct calls: the SQL path uses the index for BIGINT columns only.
//!
//! The cache follows `dateaccel`: a process-wide registry keyed by the address of the registered
//! `Arc<DataBlock>`, holding only a `Weak`. Tables are never mutated in place (DML and re-registration build a
//! new `Arc`, with a new address), so an index can never describe stale data.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use kore_core::{ColumnData, DataBlock};
use rayon::prelude::*;

use crate::ast::Expr;

/// Smaller columns scan in microseconds already.
const MIN_ROWS: usize = 4096;
/// Build the index on this lookup of a column (the earlier ones scan).
const BUILD_ON: u32 = 2;
/// Use the index only while the candidates are at most this fraction of the table (1/16).
const MAX_FRACTION_SHIFT: u32 = 4;
/// At most this many literals in an IN list.
const MAX_IN: usize = 4096;

pub(crate) struct KeyIndex {
    keys: Vec<i64>,
    /// rows of `keys[i]` are `rows[starts[i]..starts[i + 1]]`, ascending.
    starts: Vec<u32>,
    rows: Vec<u32>,
}

impl KeyIndex {
    fn build(v: &[Option<i64>]) -> Self {
        let mut pairs: Vec<(i64, u32)> =
            v.par_iter().enumerate().filter_map(|(i, x)| x.map(|k| (k, i as u32))).collect();
        pairs.par_sort_unstable();
        let mut keys = Vec::new();
        let mut starts = Vec::new();
        let mut rows = Vec::with_capacity(pairs.len());
        for (k, r) in pairs {
            if keys.last() != Some(&k) {
                keys.push(k);
                starts.push(rows.len() as u32);
            }
            rows.push(r);
        }
        starts.push(rows.len() as u32);
        Self { keys, starts, rows }
    }

    #[inline]
    pub(crate) fn rows_of(&self, k: i64) -> &[u32] {
        match self.keys.binary_search(&k) {
            Ok(i) => &self.rows[self.starts[i] as usize..self.starts[i + 1] as usize],
            Err(_) => &[],
        }
    }
}

/// Sorted index of a text column: `keys[i]` holds rows `rows[starts[i]..starts[i + 1]]`, ascending.
pub(crate) struct TextIndex {
    keys: Vec<String>,
    starts: Vec<u32>,
    rows: Vec<u32>,
}

impl TextIndex {
    /// None = not a text column.
    fn build(d: &ColumnData) -> Option<Self> {
        let mut pairs: Vec<(&str, u32)> = match d {
            ColumnData::Str(v) => {
                v.par_iter().enumerate().filter_map(|(i, x)| x.as_deref().map(|k| (k, i as u32))).collect()
            }
            ColumnData::StrDict { codes, dict } => codes
                .par_iter()
                .enumerate()
                .filter_map(|(i, &c)| dict.get(c as usize).map(|k| (k.as_str(), i as u32)))
                .collect(),
            _ => return None,
        };
        pairs.par_sort_unstable();
        let mut keys: Vec<String> = Vec::new();
        let mut starts = Vec::new();
        let mut rows = Vec::with_capacity(pairs.len());
        for (k, r) in pairs {
            if keys.last().map(String::as_str) != Some(k) {
                keys.push(k.to_string());
                starts.push(rows.len() as u32);
            }
            rows.push(r);
        }
        starts.push(rows.len() as u32);
        Some(Self { keys, starts, rows })
    }

    #[inline]
    pub(crate) fn rows_of(&self, k: &str) -> &[u32] {
        match self.keys.binary_search_by(|x| x.as_str().cmp(k)) {
            Ok(i) => &self.rows[self.starts[i] as usize..self.starts[i + 1] as usize],
            Err(_) => &[],
        }
    }
}

struct Slot {
    hits: AtomicU32,
    index: OnceLock<Arc<KeyIndex>>,
    text: OnceLock<Option<Arc<TextIndex>>>,
}

struct Entry {
    weak: Weak<DataBlock>,
    cols: Arc<Vec<Slot>>,
}

#[derive(Default)]
struct Registry {
    map: HashMap<usize, Entry>,
    sweep_at: usize,
}

static REG: Mutex<Option<Registry>> = Mutex::new(None);
static BUILDS: AtomicUsize = AtomicUsize::new(0);
static HITS: AtomicUsize = AtomicUsize::new(0);

/// Indexes built so far (testing aid).
pub fn builds() -> usize {
    BUILDS.load(Ordering::Relaxed)
}
/// Lookups answered from an index so far (testing aid).
pub fn hits() -> usize {
    HITS.load(Ordering::Relaxed)
}

/// Make the BIGINT and text columns of a freshly registered block eligible for a key index.
pub(crate) fn register(a: &Arc<DataBlock>) {
    // row numbers are u32: larger blocks are never registered, so they always scan
    if a.num_rows < MIN_ROWS || a.num_rows > u32::MAX as usize {
        return;
    }
    let eligible = a.columns.iter().any(|c| {
        c.data.len() == a.num_rows
            && matches!(&c.data, ColumnData::Int64(_) | ColumnData::Str(_) | ColumnData::StrDict { .. })
    });
    if !eligible {
        return;
    }
    let mut g = REG.lock().unwrap();
    let reg = g.get_or_insert_with(|| Registry { map: HashMap::new(), sweep_at: 64 });
    if reg.map.len() >= reg.sweep_at {
        reg.map.retain(|_, e| e.weak.strong_count() > 0);
        reg.sweep_at = (reg.map.len() * 2).max(64);
    }
    let cols = Arc::new(
        (0..a.columns.len())
            .map(|_| Slot { hits: AtomicU32::new(0), index: OnceLock::new(), text: OnceLock::new() })
            .collect(),
    );
    reg.map.insert(Arc::as_ptr(a) as usize, Entry { weak: Arc::downgrade(a), cols });
}

/// The index of column `ci` of `block`, building it on the `BUILD_ON`-th request. None = scan this time.
fn index_of(block: &DataBlock, ci: usize) -> Option<Arc<KeyIndex>> {
    let ColumnData::Int64(v) = &block.columns.get(ci)?.data else { return None };
    if v.len() < MIN_ROWS || v.len() != block.num_rows {
        return None;
    }
    let cols = {
        let g = REG.lock().unwrap();
        let e = g.as_ref()?.map.get(&(block as *const DataBlock as usize))?;
        if e.weak.strong_count() == 0 {
            return None;
        }
        e.cols.clone()
    };
    let slot = cols.get(ci)?;
    if let Some(ix) = slot.index.get() {
        return Some(ix.clone());
    }
    if slot.hits.fetch_add(1, Ordering::Relaxed) + 1 < BUILD_ON {
        return None;
    }
    Some(
        slot.index
            .get_or_init(|| {
                BUILDS.fetch_add(1, Ordering::Relaxed);
                Arc::new(KeyIndex::build(v))
            })
            .clone(),
    )
}

/// Column position of `name` in `block`: exact, then `alias.name` suffix, then case-insensitive.
fn col_pos(block: &DataBlock, name: &str) -> Option<usize> {
    let bare = name.rsplit('.').next().unwrap_or(name);
    block
        .columns
        .iter()
        .position(|c| c.name == name)
        .or_else(|| block.columns.iter().position(|c| c.name.rsplit('.').next() == Some(bare)))
        .or_else(|| {
            block.columns.iter().position(|c| c.name.rsplit('.').next().is_some_and(|n| n.eq_ignore_ascii_case(bare)))
        })
}

/// `col = int` / `int = col` / `col IN (ints)`: the column name and the literals.
fn key_lookup(e: &Expr) -> Option<(String, Vec<i64>)> {
    use crate::ast::BinOpKind;
    match e {
        Expr::BinOp { op: BinOpKind::Eq, left, right } => match (left.as_ref(), right.as_ref()) {
            (c, Expr::Int(k)) | (Expr::Int(k), c) => Some((crate::rewrite::col_ref(c)?, vec![*k])),
            _ => None,
        },
        Expr::In { expr, values, negated: false } if !values.is_empty() && values.len() <= MAX_IN => {
            let c = crate::rewrite::col_ref(expr)?;
            let ks = values
                .iter()
                .map(|v| if let Expr::Int(k) = v { Some(*k) } else { None })
                .collect::<Option<Vec<i64>>>()?;
            Some((c, ks))
        }
        _ => None,
    }
}

/// Rows of `block` for which `pred` is TRUE, ascending, when a key index can answer it. None = scan.
pub(crate) fn filter_idx(pred: &Expr, block: &DataBlock) -> Option<Vec<usize>> {
    if crate::testing::no_key_index() || block.num_rows < MIN_ROWS {
        return None;
    }
    let mut conj = Vec::new();
    crate::rewrite::split_conjuncts(pred, &mut conj);
    let (at, col, keys) = conj.iter().enumerate().find_map(|(i, c)| {
        let (col, keys) = key_lookup(c)?;
        let ci = col_pos(block, &col)?;
        matches!(block.columns[ci].data, ColumnData::Int64(_)).then_some((i, ci, keys))
    })?;
    let ix = index_of(block, col)?;
    let limit = block.num_rows >> MAX_FRACTION_SHIFT;
    let parts: Vec<&[u32]> = keys.iter().map(|k| ix.rows_of(*k)).collect();
    let total: usize = parts.iter().map(|p| p.len()).sum();
    if total > limit {
        return None;
    }
    let mut cand: Vec<usize> = Vec::with_capacity(total);
    for p in parts {
        cand.extend(p.iter().map(|&x| x as usize));
    }
    if keys.len() > 1 {
        cand.sort_unstable();
        cand.dedup();
    }
    HITS.fetch_add(1, Ordering::Relaxed);
    conj.remove(at);
    let Some(rest) = crate::rewrite::and_all(conj) else { return Some(cand) };
    if cand.is_empty() {
        return Some(cand);
    }
    let sub = block.select_rows(&cand);
    let keep = crate::vecexpr::filter_idx(&rest, &sub)?;
    Some(keep.into_iter().map(|i| cand[i]).collect())
}

/// The column slots of a registered, still-live `block`.
fn slots(block: &DataBlock) -> Option<Arc<Vec<Slot>>> {
    let g = REG.lock().unwrap();
    let e = g.as_ref()?.map.get(&(block as *const DataBlock as usize))?;
    if e.weak.strong_count() == 0 {
        return None;
    }
    Some(e.cols.clone())
}

/// The index of column `ci` of a registered `block`, built now if needed (no adaptive wait).
fn index_now(block: &DataBlock, ci: usize) -> Option<Arc<KeyIndex>> {
    let ColumnData::Int64(v) = &block.columns.get(ci)?.data else { return None };
    if v.len() != block.num_rows {
        return None;
    }
    let cols = slots(block)?;
    Some(
        cols.get(ci)?
            .index
            .get_or_init(|| {
                BUILDS.fetch_add(1, Ordering::Relaxed);
                Arc::new(KeyIndex::build(v))
            })
            .clone(),
    )
}

/// The text index of column `ci` of a registered `block`, built now if needed.
fn text_index_now(block: &DataBlock, ci: usize) -> Option<Arc<TextIndex>> {
    let d = &block.columns.get(ci)?.data;
    if d.len() != block.num_rows {
        return None;
    }
    let cols = slots(block)?;
    cols.get(ci)?
        .text
        .get_or_init(|| {
            let ix = TextIndex::build(d).map(Arc::new);
            if ix.is_some() {
                BUILDS.fetch_add(1, Ordering::Relaxed);
            }
            ix
        })
        .clone()
}

/// The rows of `parts` (each ascending) as one ascending list without duplicates.
fn merge_parts(parts: &[&[u32]]) -> Vec<usize> {
    let mut out: Vec<usize> = Vec::with_capacity(parts.iter().map(|p| p.len()).sum());
    for p in parts {
        out.extend(p.iter().map(|&r| r as usize));
    }
    if parts.len() > 1 {
        out.sort_unstable();
        out.dedup();
    }
    out
}

/// `columns` of `b` (None = all) at `rows`, with bare column names.
fn gather(
    b: &DataBlock,
    table: &str,
    rows: &[usize],
    columns: Option<&[&str]>,
) -> Result<DataBlock, kore_core::KoreError> {
    use kore_core::{Column, KoreError};
    let pick: Vec<usize> = match columns {
        None => (0..b.columns.len()).collect(),
        Some(cs) => cs
            .iter()
            .map(|c| col_pos(b, c).ok_or_else(|| KoreError::InvalidArgument(format!("unknown column {c} in {table}"))))
            .collect::<Result<_, _>>()?,
    };
    let one = |i: usize| {
        let c = &b.columns[i];
        Column { name: c.name.rsplit('.').next().unwrap_or(&c.name).to_string(), data: c.data.take_rows_compact(rows) }
    };
    // several columns of many rows: one task per column, like the SQL load path
    let cols = if pick.len() > 1 && rows.len() >= 1024 {
        pick.into_par_iter().map(one).collect()
    } else {
        pick.into_iter().map(one).collect()
    };
    Ok(DataBlock { columns: cols, num_rows: rows.len() })
}

impl crate::KqlContext {
    /// Rows of `table` whose BIGINT column `key_col` equals one of `keys`, without SQL: the same rows, in the same
    /// (ascending table) order, as `SELECT <columns> FROM table WHERE key_col IN (keys)`. `columns` = None keeps
    /// every column. Uses the key index of the column (built on the first call for a registered table of at least
    /// 4,096 rows); smaller or unregistered tables are scanned.
    pub fn lookup(
        &self,
        table: &str,
        key_col: &str,
        keys: &[i64],
        columns: Option<&[&str]>,
    ) -> Result<DataBlock, kore_core::KoreError> {
        use kore_core::KoreError;
        let b = self.get(table).ok_or_else(|| KoreError::InvalidArgument(format!("unknown table: {table}")))?;
        let ci = col_pos(b, key_col)
            .ok_or_else(|| KoreError::InvalidArgument(format!("unknown column {key_col} in {table}")))?;
        let ColumnData::Int64(v) = &b.columns[ci].data else {
            return Err(KoreError::InvalidArgument(format!("lookup column {key_col} of {table} is not BIGINT")));
        };
        let rows: Vec<usize> =
            match (b.num_rows >= MIN_ROWS && !crate::testing::no_key_index()).then(|| index_now(b, ci)).flatten() {
                Some(ix) => {
                    HITS.fetch_add(1, Ordering::Relaxed);
                    merge_parts(&keys.iter().map(|k| ix.rows_of(*k)).collect::<Vec<_>>())
                }
                None => {
                    let want: std::collections::HashSet<i64> = keys.iter().copied().collect();
                    v.iter().enumerate().filter(|(_, x)| x.is_some_and(|k| want.contains(&k))).map(|(i, _)| i).collect()
                }
            };
        gather(b, table, &rows, columns)
    }

    /// `lookup` for a text key column (`Str` or `StrDict`): the same rows, in the same order, as
    /// `SELECT <columns> FROM table WHERE key_col IN ('k1', ...)` (exact, case-sensitive match; NULL never matches).
    pub fn lookup_text(
        &self,
        table: &str,
        key_col: &str,
        keys: &[&str],
        columns: Option<&[&str]>,
    ) -> Result<DataBlock, kore_core::KoreError> {
        use kore_core::KoreError;
        let b = self.get(table).ok_or_else(|| KoreError::InvalidArgument(format!("unknown table: {table}")))?;
        let ci = col_pos(b, key_col)
            .ok_or_else(|| KoreError::InvalidArgument(format!("unknown column {key_col} in {table}")))?;
        let d = &b.columns[ci].data;
        if !matches!(d, ColumnData::Str(_) | ColumnData::StrDict { .. }) {
            return Err(KoreError::InvalidArgument(format!("lookup column {key_col} of {table} is not text")));
        }
        let rows: Vec<usize> = match (b.num_rows >= MIN_ROWS && !crate::testing::no_key_index())
            .then(|| text_index_now(b, ci))
            .flatten()
        {
            Some(ix) => {
                HITS.fetch_add(1, Ordering::Relaxed);
                merge_parts(&keys.iter().map(|k| ix.rows_of(k)).collect::<Vec<_>>())
            }
            None => {
                let want: std::collections::HashSet<&str> = keys.iter().copied().collect();
                match d {
                    ColumnData::Str(v) => v
                        .iter()
                        .enumerate()
                        .filter(|(_, x)| x.as_deref().is_some_and(|k| want.contains(k)))
                        .map(|(i, _)| i)
                        .collect(),
                    ColumnData::StrDict { codes, dict } => codes
                        .iter()
                        .enumerate()
                        .filter(|(_, &c)| dict.get(c as usize).is_some_and(|k| want.contains(k.as_str())))
                        .map(|(i, _)| i)
                        .collect(),
                    _ => unreachable!(),
                }
            }
        };
        gather(b, table, &rows, columns)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_rows_are_ascending_and_skip_nulls() {
        let v: Vec<Option<i64>> = vec![Some(3), None, Some(1), Some(3), Some(-2), Some(3), None, Some(1)];
        let ix = KeyIndex::build(&v);
        assert_eq!(ix.rows_of(3), &[0, 3, 5]);
        assert_eq!(ix.rows_of(1), &[2, 7]);
        assert_eq!(ix.rows_of(-2), &[4]);
        assert!(ix.rows_of(0).is_empty());
        assert!(ix.rows_of(i64::MAX).is_empty());
    }

    #[test]
    fn text_index_rows_are_ascending_and_skip_nulls_plain_and_dict() {
        let plain = ColumnData::Str(vec![
            Some("b".into()),
            None,
            Some("a".into()),
            Some("b".into()),
            Some("".into()),
            Some("B".into()),
        ]);
        let dict = ColumnData::StrDict {
            codes: vec![1, kore_core::DICT_NULL, 0, 1, 2, 3],
            dict: vec!["a".into(), "b".into(), "".into(), "B".into()],
        };
        for d in [plain, dict] {
            let ix = TextIndex::build(&d).unwrap();
            assert_eq!(ix.rows_of("b"), &[0, 3]);
            assert_eq!(ix.rows_of("a"), &[2]);
            assert_eq!(ix.rows_of(""), &[4]);
            assert_eq!(ix.rows_of("B"), &[5]);
            assert!(ix.rows_of("c").is_empty());
        }
        assert!(TextIndex::build(&ColumnData::Int64(vec![Some(1)])).is_none());
    }
}
