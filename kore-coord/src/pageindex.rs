//! Page-level pruning of Parquet objects from their page index, and row-group pruning from bloom filters
//! (docs/PAGE_INDEX.md).
//!
//! * [`page_plan`]: for the row groups a filter may match, the ColumnIndex of the filter's columns and the OffsetIndex
//!   of the read columns are loaded; the filter is evaluated per row segment (rows between two consecutive page
//!   boundaries of any filter column, so each filter column has exactly one page in a segment) with the same prover
//!   as row-group pruning ([`crate::stats_prune::may_match`]); the kept segments become the rows to read, and the
//!   reader then fetches only the pages holding them.
//! * [`bloom_retain`]: row groups whose split-block bloom filter rejects every literal of an `=` / `IN` on an integer
//!   or text column are dropped.
//!
//! Off switches: [`set_no_page_index`] / env `KORE_NO_PAGE_INDEX=1`, [`set_no_bloom`] / env `KORE_NO_BLOOM=1`.

use std::collections::HashSet;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use crate::pushdown::{flat_leaf, rg_col_stats, typed_domain, Bounds, LazyParquetTable};
use crate::stats_prune::{literal, may_match, ColStats, Domain, Lit};
use kore_core::KoreError;
use kore_sql::ast::{BinOpKind, Expr};

/// Needed byte ranges closer than this are fetched in one request (page index entries and data pages).
pub const PAGE_GAP: u64 = 8 * 1024;

static NO_PAGE_INDEX: AtomicBool = AtomicBool::new(false);
static NO_BLOOM: AtomicBool = AtomicBool::new(false);

fn env_flag(name: &str, cell: &'static OnceLock<bool>) -> bool {
    *cell.get_or_init(|| std::env::var_os(name).is_some_and(|v| !v.is_empty() && v != "0"))
}

/// Turn page-index reads off (`true`): every read takes whole column chunks, as before.
pub fn set_no_page_index(on: bool) {
    NO_PAGE_INDEX.store(on, Ordering::Relaxed);
}
pub fn no_page_index() -> bool {
    static E: OnceLock<bool> = OnceLock::new();
    NO_PAGE_INDEX.load(Ordering::Relaxed) || env_flag("KORE_NO_PAGE_INDEX", &E)
}

/// Turn bloom-filter row-group pruning off (`true`).
pub fn set_no_bloom(on: bool) {
    NO_BLOOM.store(on, Ordering::Relaxed);
}
pub fn no_bloom() -> bool {
    static E: OnceLock<bool> = OnceLock::new();
    NO_BLOOM.load(Ordering::Relaxed) || env_flag("KORE_NO_BLOOM", &E)
}

/// Would `cmp_str` compare `s` as an instant against another date-like value? (same test as the prover's)
fn date_like(s: &str) -> bool {
    s.len() >= 8 && s.as_bytes()[4] == b'-'
}

// ── A compiled filter: IN-lists checked by binary search ───────────────────────────────────────────────────────

/// `w` with large literal IN-lists pre-sorted, so a chunk's range is checked in O(log n) instead of one comparison
/// per literal. Everything else is the prover itself; the answers are those of `may_match(w, ..)`.
pub(crate) enum Pred<'a> {
    And(Box<Pred<'a>>, Box<Pred<'a>>),
    Or(Box<Pred<'a>>, Box<Pred<'a>>),
    /// `col IN (integers)`, sorted
    InInt {
        col: &'a str,
        vals: Vec<i64>,
        e: &'a Expr,
    },
    /// `col IN (texts)`, none date-like, sorted byte-wise
    InText {
        col: &'a str,
        vals: Vec<Vec<u8>>,
        e: &'a Expr,
    },
    Leaf(&'a Expr),
}

pub(crate) fn compile(e: &Expr) -> Pred<'_> {
    match e {
        Expr::BinOp { op: BinOpKind::And, left, right } => Pred::And(Box::new(compile(left)), Box::new(compile(right))),
        Expr::BinOp { op: BinOpKind::Or, left, right } => Pred::Or(Box::new(compile(left)), Box::new(compile(right))),
        Expr::In { expr, values, negated: false } if values.len() >= 8 => {
            let col = match &**expr {
                Expr::Col(c) | Expr::QualCol(_, c) => c.as_str(),
                _ => return Pred::Leaf(e),
            };
            let lits: Option<Vec<Lit>> = values.iter().map(literal).collect();
            let Some(lits) = lits else { return Pred::Leaf(e) };
            if lits.iter().all(|l| matches!(l, Lit::Int(_))) {
                let mut vals: Vec<i64> =
                    lits.iter().map(|l| if let Lit::Int(i) = l { *i } else { unreachable!() }).collect();
                vals.sort_unstable();
                vals.dedup();
                return Pred::InInt { col, vals, e };
            }
            if lits.iter().all(|l| matches!(l, Lit::Str(s) if !date_like(s))) {
                let mut vals: Vec<Vec<u8>> = lits
                    .iter()
                    .map(|l| if let Lit::Str(s) = l { s.as_bytes().to_vec() } else { unreachable!() })
                    .collect();
                vals.sort_unstable();
                vals.dedup();
                return Pred::InText { col, vals, e };
            }
            Pred::Leaf(e)
        }
        _ => Pred::Leaf(e),
    }
}

fn all_null(s: &ColStats) -> bool {
    s.rows == 0 || s.nulls == Some(s.rows)
}

pub(crate) fn eval(p: &Pred<'_>, stats: &dyn Fn(&str) -> Option<ColStats>) -> bool {
    match p {
        Pred::And(a, b) => eval(a, stats) && eval(b, stats),
        Pred::Or(a, b) => eval(a, stats) || eval(b, stats),
        Pred::Leaf(e) => may_match(e, stats),
        Pred::InInt { col, vals, e } => {
            let Some(s) = stats(col) else { return true };
            if all_null(&s) {
                return false;
            }
            match &s.domain {
                Some(Domain::Int { lo, hi }) => {
                    let i = vals.partition_point(|v| v < lo);
                    i < vals.len() && vals[i] <= *hi
                }
                _ => may_match(e, stats),
            }
        }
        Pred::InText { col, vals, e } => {
            let Some(s) = stats(col) else { return true };
            if all_null(&s) {
                return false;
            }
            match &s.domain {
                Some(Domain::Text { lo, hi, .. }) => {
                    let i = vals.partition_point(|v| v.as_slice() < lo.as_slice());
                    i < vals.len() && vals[i].as_slice() <= hi.as_slice()
                }
                _ => may_match(e, stats),
            }
        }
    }
}

// ── Page statistics ───────────────────────────────────────────────────────────────────────────────────────────

/// Statistics of leaf `leaf` (root `root`) over `rows` rows that all lie in page `p` of its chunk.
fn page_col_stats(
    t: &LazyParquetTable,
    root: usize,
    leaf: usize,
    cp: &kore_parquet::ColumnPages,
    p: usize,
    rows: u64,
) -> Option<ColStats> {
    use parquet::basic::Type as Phys;
    if cp.null_pages[p] {
        return Some(ColStats { domain: None, nulls: Some(rows), rows });
    }
    let nulls = match &cp.null_counts {
        Some(v) if v[p] == 0 => Some(0),
        _ => None,
    };
    let (lo, hi) = (cp.min[p].as_slice(), cp.max[p].as_slice());
    let phys = t.metadata().file_metadata().schema_descr().column(leaf).physical_type();
    fn le<const N: usize>(b: &[u8]) -> Option<[u8; N]> {
        b.try_into().ok()
    }
    let b = match phys {
        Phys::INT32 => {
            Bounds::I32(le::<4>(lo).zip(le::<4>(hi)).map(|(a, b)| (i32::from_le_bytes(a), i32::from_le_bytes(b))))
        }
        Phys::INT64 => {
            Bounds::I64(le::<8>(lo).zip(le::<8>(hi)).map(|(a, b)| (i64::from_le_bytes(a), i64::from_le_bytes(b))))
        }
        Phys::FLOAT => {
            Bounds::F32(le::<4>(lo).zip(le::<4>(hi)).map(|(a, b)| (f32::from_le_bytes(a), f32::from_le_bytes(b))))
        }
        Phys::DOUBLE => {
            Bounds::F64(le::<8>(lo).zip(le::<8>(hi)).map(|(a, b)| (f64::from_le_bytes(a), f64::from_le_bytes(b))))
        }
        Phys::BOOLEAN => Bounds::Bool((lo.len() == 1 && hi.len() == 1).then(|| (lo[0] != 0, hi[0] != 0))),
        // page index min / max are bounds (a truncated min is a prefix, a truncated max is rounded up)
        Phys::BYTE_ARRAY => Bounds::Bytes(Some((lo, hi)), true),
        _ => Bounds::Other,
    };
    let domain = typed_domain(t, root, leaf, b)?;
    Some(ColStats { domain, nulls, rows })
}

/// Bytes of an OffsetIndex entry with one page are at most about 20; more means the chunk has several pages.
fn several_pages(t: &LazyParquetTable, rg: usize, leaf: usize) -> bool {
    t.metadata().row_group(rg).column(leaf).offset_index_length().is_some_and(|l| l > 20)
}

/// The rows of the row groups `keep` (counted over them, in order) that the page index allows `w` to match, and the
/// row groups that hold any of them. `None` = nothing gained (no page index, a nested read column, no filter column
/// with page statistics, or no page ruled out): read as before. The OffsetIndex of every chunk of `read_cols` in
/// the returned row groups is loaded into `t`, so `t.read_rows` with these rows fetches only their pages.
pub(crate) fn page_plan(
    t: &mut LazyParquetTable,
    w: &Expr,
    keep: &[usize],
    read_cols: &[String],
) -> Result<Option<(Vec<usize>, Vec<usize>)>, KoreError> {
    if no_page_index() || keep.is_empty() {
        return Ok(None);
    }
    // filter columns with flat leaves
    let mut refs = Vec::new();
    if !kore_sql::rewrite::referenced_cols(w, &mut refs) {
        return Ok(None);
    }
    let mut fcols: Vec<(usize, usize)> = Vec::new();
    for r in &refs {
        let bare = r.rsplit('.').next().unwrap_or(r);
        for name in [r.as_str(), bare] {
            if let Some(x) = flat_leaf(t, name) {
                if !fcols.contains(&x) {
                    fcols.push(x);
                }
            }
        }
    }
    if fcols.is_empty() {
        return Ok(None);
    }
    if !keep.iter().any(|&rg| fcols.iter().any(|&(_, leaf)| several_pages(t, rg, leaf))) {
        return Ok(None);
    }
    // read leaves: every leaf of the read columns; nested columns are read whole
    let sd = t.metadata().file_metadata().schema_descr_ptr();
    let roots: Vec<usize> = read_cols.iter().filter_map(|c| t.columns().iter().position(|n| n == c)).collect();
    let mut oi: Vec<usize> = (0..sd.num_columns()).filter(|&l| roots.contains(&sd.get_column_root_idx(l))).collect();
    if oi.iter().any(|&l| sd.column(l).max_rep_level() != 0) {
        return Ok(None);
    }
    for &(_, l) in &fcols {
        if !oi.contains(&l) {
            oi.push(l);
        }
    }
    let ci: Vec<usize> = fcols.iter().map(|x| x.1).collect();
    if !t.load_page_index(keep, &ci, &oi)? {
        return Ok(None);
    }

    let pred = compile(w);
    let rows_of = t.row_group_rows();
    let mut keep2 = Vec::new();
    let mut out: Vec<usize> = Vec::new();
    let (mut total, mut base) = (0u64, 0usize);
    for &rg in keep {
        let n = rows_of[rg];
        total += n;
        let ranges = rg_ranges(t, &pred, rg, n, &fcols);
        if ranges.is_empty() {
            continue;
        }
        keep2.push(rg);
        for r in ranges {
            out.extend(base + r.start as usize..base + r.end as usize);
        }
        base += n as usize;
    }
    if out.len() as u64 == total {
        return Ok(None);
    }
    Ok(Some((keep2, out)))
}

/// Row ranges of row group `rg` (`n` rows) that may match, from the page statistics of `fcols`.
fn rg_ranges(t: &LazyParquetTable, pred: &Pred<'_>, rg: usize, n: u64, fcols: &[(usize, usize)]) -> Vec<Range<u64>> {
    // filter columns with both indexes for this row group
    let cols: Vec<(usize, usize, &kore_parquet::ColumnPages, &Vec<kore_parquet::PageLoc>)> = fcols
        .iter()
        .filter_map(|&(root, leaf)| {
            let cp = t.col_pages.get(&(rg, leaf))?;
            let locs = t.offsets.get(&(rg, leaf))?;
            (cp.num_pages() == locs.len()).then_some((root, leaf, cp, locs))
        })
        .collect();
    if cols.is_empty() {
        #[allow(clippy::single_range_in_vec_init)] // one page range covering every row
        let all = vec![0..n];
        return all;
    }
    let mut bounds: Vec<u64> = cols.iter().flat_map(|c| c.3.iter().map(|p| p.first_row)).filter(|&r| r < n).collect();
    bounds.push(n);
    bounds.sort_unstable();
    bounds.dedup();
    let mut cur: Vec<usize> = vec![0; cols.len()];
    let mut out: Vec<Range<u64>> = Vec::new();
    for s in 0..bounds.len() - 1 {
        let (a, b) = (bounds[s], bounds[s + 1]);
        for (ci, c) in cols.iter().enumerate() {
            while cur[ci] + 1 < c.3.len() && c.3[cur[ci] + 1].first_row <= a {
                cur[ci] += 1;
            }
        }
        let stats = |name: &str| -> Option<ColStats> {
            let (_, leaf) = flat_leaf(t, name)?;
            match cols.iter().position(|c| c.1 == leaf) {
                Some(ci) => page_col_stats(t, cols[ci].0, leaf, cols[ci].2, cur[ci], b - a),
                None => rg_col_stats(t, rg, name),
            }
        };
        if eval(pred, &stats) {
            match out.last_mut() {
                Some(last) if last.end == a => last.end = b,
                _ => out.push(a..b),
            }
        }
    }
    out
}

// ── Bloom filters ─────────────────────────────────────────────────────────────────────────────────────────────

/// `(column, literals)` of every `col = lit` / `lit = col` / `col IN (..)` node of `w` (at any depth).
fn eq_nodes<'a>(e: &'a Expr, out: &mut Vec<(&'a str, Vec<Lit>)>) {
    match e {
        Expr::BinOp { op: BinOpKind::And | BinOpKind::Or, left, right } => {
            eq_nodes(left, out);
            eq_nodes(right, out);
        }
        _ => {
            if let Some(x) = eq_node(e) {
                out.push(x)
            }
        }
    }
}

fn col_of(x: &Expr) -> Option<&str> {
    match x {
        Expr::Col(c) | Expr::QualCol(_, c) => Some(c.as_str()),
        _ => None,
    }
}

fn eq_node(e: &Expr) -> Option<(&str, Vec<Lit>)> {
    let col = col_of;
    match e {
        Expr::BinOp { op: BinOpKind::Eq, left, right } => {
            if let (Some(c), Some(l)) = (col(left), literal(right)) {
                return Some((c, vec![l]));
            }
            if let (Some(l), Some(c)) = (literal(left), col(right)) {
                return Some((c, vec![l]));
            }
            None
        }
        Expr::In { expr, values, negated: false } if !values.is_empty() => {
            Some((col(expr)?, values.iter().map(literal).collect::<Option<Vec<_>>>()?))
        }
        _ => None,
    }
}

/// May some literal be in the column chunk, by its bloom filter? `None` = the filter cannot tell.
fn bloom_may(t: &LazyParquetTable, rg: usize, col: &str, lits: &[Lit]) -> Option<bool> {
    use arrow_schema::DataType as A;
    use parquet::basic::Type as Phys;
    let (root, leaf) = flat_leaf(t, col)?;
    let f = t.blooms.get(&(rg, leaf))?.as_ref()?;
    let atype = t.arrow_types()?.get(root)?;
    let phys = t.metadata().file_metadata().schema_descr().column(leaf).physical_type();
    let mut any = false;
    for l in lits {
        let hit = match (atype, phys, l) {
            (A::Int8 | A::Int16 | A::Int32 | A::Int64, Phys::INT32, Lit::Int(x)) => match i32::try_from(*x) {
                Ok(v) => f.check(&v),
                Err(_) => return None,
            },
            (A::Int64, Phys::INT64, Lit::Int(x)) => f.check(x),
            (A::Utf8 | A::LargeUtf8, Phys::BYTE_ARRAY, Lit::Str(s)) if !date_like(s) => f.check(s.as_str()),
            _ => return None,
        };
        if hit {
            any = true;
            break;
        }
    }
    Some(any)
}

fn bloom_eval(t: &LazyParquetTable, rg: usize, e: &Expr) -> bool {
    match e {
        Expr::BinOp { op: BinOpKind::And, left, right } => bloom_eval(t, rg, left) && bloom_eval(t, rg, right),
        Expr::BinOp { op: BinOpKind::Or, left, right } => bloom_eval(t, rg, left) || bloom_eval(t, rg, right),
        _ => match eq_node(e) {
            Some((c, lits)) => bloom_may(t, rg, c, &lits).unwrap_or(true),
            None => true,
        },
    }
}

/// Drop from `keep` the row groups whose bloom filters prove that no row can make `w` TRUE. Only chunks with a
/// bloom filter of known length on a column of an `=` / `IN` node are fetched.
pub(crate) fn bloom_retain(t: &mut LazyParquetTable, w: &Expr, keep: &mut Vec<usize>) -> Result<(), KoreError> {
    if no_bloom() || keep.is_empty() {
        return Ok(());
    }
    let mut nodes = Vec::new();
    eq_nodes(w, &mut nodes);
    let leaves: HashSet<usize> = nodes.iter().filter_map(|(c, _)| flat_leaf(t, c).map(|x| x.1)).collect();
    if leaves.is_empty() {
        return Ok(());
    }
    let mut todo: Vec<(usize, usize, u64, usize)> = Vec::new();
    for &rg in keep.iter() {
        for &leaf in &leaves {
            if t.blooms.contains_key(&(rg, leaf)) {
                continue;
            }
            let c = t.metadata().row_group(rg).column(leaf);
            match (c.bloom_filter_offset(), c.bloom_filter_length()) {
                (Some(o), Some(l)) if o >= 0 && l > 0 => todo.push((rg, leaf, o as u64, l as usize)),
                _ => {
                    t.blooms.insert((rg, leaf), None);
                }
            }
        }
    }
    if todo.is_empty()
        && !keep.iter().any(|&rg| leaves.iter().any(|&l| t.blooms.get(&(rg, l)).is_some_and(|b| b.is_some())))
    {
        return Ok(());
    }
    for (rg, leaf, o, l) in todo {
        let f = t.fetch_range(o, l).ok().and_then(|b| parquet::bloom_filter::Sbbf::from_bytes(&b).ok());
        t.blooms.insert((rg, leaf), f);
    }
    let tt: &LazyParquetTable = t;
    keep.retain(|&rg| bloom_eval(tt, rg, w));
    Ok(())
}

#[cfg(test)]
#[path = "pageindex_tests.rs"]
mod tests;
