//! Scan every Parquet object under one prefix into a single table
//! (docs/PREFIX_SCAN.md).
//!
//! For each object, in parallel:
//! 1. one range request for the footer (the size comes from the listing, see
//!    [`LazyParquetTable::open_sized`]);
//! 2. row groups whose min/max / null-count statistics prove that no row can
//!    make the filter TRUE are skipped ([`crate::stats_prune`]); an object with
//!    no row group left is not read at all;
//! 3. if the filter has AND-parts on integer columns only (e.g. `ItemId IN (..)`), those columns are read
//!    first; an object where no row passes them is skipped without reading the other columns;
//! 4. only the needed columns of the kept row groups are fetched;
//! 5. the filter is applied exactly (vectorised evaluator, else the SQL engine), so the result equals
//!    `SELECT <columns> FROM <all objects> WHERE <filter>`.
//!
//! Several prefixes can be scanned as one table with one shared work queue ([`scan_parquet_prefixes`]).
//!
//! Every error names the object; an object is never skipped because of an
//! error.

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::pushdown::{row_groups_may_match, single_table_stmt, sql_words, LazyParquetTable};
use kore_core::{Column, DataBlock, KoreError};
use kore_object_store::ObjectStore;
use kore_sql::ast::Expr;
use kore_sql::KqlContext;

/// What to read. `columns = None` reads every column; `filter = None` keeps every row.
#[derive(Debug, Clone)]
pub struct PrefixScan {
    pub columns: Option<Vec<String>>,
    /// A SQL boolean expression over the object's columns (the text after WHERE).
    pub filter: Option<String>,
    pub threads: usize,
    /// Skip row groups / objects by statistics (off = read every row group, for comparison).
    pub prune: bool,
    /// Bytes fetched from the end of each object to get its footer in one request.
    pub tail_guess: u64,
    /// Keep a local copy of every object of at most `cache_max_object` bytes under this directory, named by
    /// key, size and last-modified time from the listing; a later scan reads unchanged objects from disk.
    /// None = no cache. Only objects whose listing has a modified time are cached.
    pub cache_dir: Option<std::path::PathBuf>,
    pub cache_max_object: u64,
    /// Read the integer columns of the filter first and skip an object when no row passes them.
    pub probe: bool,
    /// Add a text column for every `name=value` directory in an object's key (`LoadDate=2026-01-05/part-0.parquet`
    /// gives column `LoadDate`). Added after the filter, so the filter cannot use them.
    pub hive_partitions: bool,
}

impl Default for PrefixScan {
    fn default() -> Self {
        // measured on 1,387 Spark files on S3 (docs/PREFIX_SCAN.md): 128 threads, 16 KiB tail were fastest
        Self {
            columns: None,
            filter: None,
            threads: 128,
            prune: true,
            tail_guess: 16 * 1024,
            cache_dir: None,
            cache_max_object: 64 << 20,
            probe: true,
            hive_partitions: false,
        }
    }
}

/// What one scan did with one object (evidence records, docs/DIRECTION.md P1).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FileRead {
    pub key: String,
    pub size: u64,
    pub row_groups: usize,
    pub row_groups_read: usize,
    pub rows_read: usize,
    /// rows the object contributed to the result (after filter and deletes)
    pub rows_out: usize,
}

/// Numbers of one scan.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PrefixScanReport {
    /// Parquet objects under the prefix (other keys, e.g. `_SUCCESS`, are ignored).
    pub objects: usize,
    pub objects_bytes: u64,
    /// Objects that returned no row: no row group left after pruning, or none passed the probe.
    pub objects_skipped: usize,
    /// Of `objects_skipped`, those rejected by the integer-column probe (only those columns were read).
    pub objects_probe_skipped: usize,
    /// Prefixes listed.
    pub prefixes: usize,
    pub row_groups: usize,
    pub row_groups_read: usize,
    /// Rows decoded from the kept row groups, before the exact filter.
    pub rows_read: usize,
    /// Rows in the result.
    pub rows_out: usize,
    /// Bytes requested from the store (footer requests + column chunks).
    pub bytes_fetched: u64,
    pub requests: usize,
    pub list_ms: f64,
    pub scan_ms: f64,
    /// Objects served from the local cache / fetched whole and written to it.
    pub cache_hits: usize,
    pub cache_writes: usize,
    /// One entry per object scanned, in work order (evidence records, docs/DIRECTION.md P1).
    pub files: Vec<FileRead>,
}

/// Counts requests and bytes on the way to the real store.
struct Counting {
    inner: Arc<dyn ObjectStore>,
    requests: AtomicUsize,
    bytes: AtomicUsize,
}

impl ObjectStore for Counting {
    fn store_name(&self) -> &str {
        self.inner.store_name()
    }
    fn put(&self, p: &str, d: &[u8]) -> Result<(), KoreError> {
        self.inner.put(p, d)
    }
    fn get(&self, p: &str) -> Result<Vec<u8>, KoreError> {
        let v = self.inner.get(p)?;
        self.requests.fetch_add(1, Ordering::Relaxed);
        self.bytes.fetch_add(v.len(), Ordering::Relaxed);
        Ok(v)
    }
    fn get_range(&self, p: &str, start: u64, len: usize) -> Result<Vec<u8>, KoreError> {
        let v = self.inner.get_range(p, start, len)?;
        self.requests.fetch_add(1, Ordering::Relaxed);
        self.bytes.fetch_add(v.len(), Ordering::Relaxed);
        Ok(v)
    }
    fn object_size(&self, p: &str) -> Result<u64, KoreError> {
        self.requests.fetch_add(1, Ordering::Relaxed);
        self.inner.object_size(p)
    }
    fn delete(&self, p: &str) -> Result<(), KoreError> {
        self.inner.delete(p)
    }
    fn list(&self, p: &str) -> Result<Vec<kore_object_store::ObjectMeta>, KoreError> {
        self.inner.list(p)
    }
}

/// FNV-1a 64 of `s`: a stable file name for an object key.
fn fnv64(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3))
}

/// Serves objects from a local copy when one exists for the listed (size, modified); otherwise fetches a
/// small object whole once, writes the copy (temp file + rename) and serves from it. Larger objects and
/// objects without a modified time go to the store as range reads. The footer request of an object without a
/// copy goes to the store as a range read (unless it covers the whole object, which is then kept), so an object
/// whose row groups / pages are all ruled out by its footer is never downloaded whole.
struct CacheStore {
    inner: Arc<dyn ObjectStore>,
    dir: std::path::PathBuf,
    max: u64,
    meta: std::collections::HashMap<String, (u64, u64)>,
    hits: AtomicUsize,
    writes: AtomicUsize,
    /// whole objects already in memory during this scan
    mem: Mutex<std::collections::HashMap<String, Arc<Vec<u8>>>>,
}

impl CacheStore {
    fn file(&self, key: &str) -> Option<std::path::PathBuf> {
        let (size, modified) = *self.meta.get(key)?;
        (size <= self.max).then(|| self.dir.join(format!("{:016x}-{size}-{modified}.parquet", fnv64(key))))
    }

    /// The object from memory or from its local copy, if held.
    fn held(&self, key: &str) -> Option<Arc<Vec<u8>>> {
        let path = self.file(key)?;
        if let Some(b) = self.mem.lock().unwrap().get(key) {
            return Some(b.clone());
        }
        let size = self.meta[key].0;
        match std::fs::read(&path) {
            Ok(b) if b.len() as u64 == size => {
                self.hits.fetch_add(1, Ordering::Relaxed);
                let b = Arc::new(b);
                self.mem.lock().unwrap().insert(key.to_string(), b.clone());
                Some(b)
            }
            _ => None,
        }
    }

    fn whole(&self, key: &str) -> Result<Option<Arc<Vec<u8>>>, KoreError> {
        self.whole_with(key, None)
    }

    /// [`CacheStore::whole`]; `first`: the whole object as just fetched by a range request covering it.
    fn whole_with(&self, key: &str, first: Option<Vec<u8>>) -> Result<Option<Arc<Vec<u8>>>, KoreError> {
        let Some(path) = self.file(key) else { return Ok(None) };
        if let Some(b) = self.mem.lock().unwrap().get(key) {
            return Ok(Some(b.clone()));
        }
        let size = self.meta[key].0;
        let bytes = match std::fs::read(&path) {
            Ok(b) if b.len() as u64 == size => {
                self.hits.fetch_add(1, Ordering::Relaxed);
                b
            }
            _ => {
                let b = match first {
                    Some(b) => b,
                    None => self.inner.get(key)?,
                };
                if b.len() as u64 != size {
                    return Err(KoreError::InvalidArgument(format!("{key}: listed {size} bytes, fetched {}", b.len())));
                }
                std::fs::create_dir_all(&self.dir).ok();
                let tmp = path.with_extension(format!("tmp{}", std::process::id()));
                if std::fs::write(&tmp, &b).is_ok() && std::fs::rename(&tmp, &path).is_ok() {
                    self.writes.fetch_add(1, Ordering::Relaxed);
                } else {
                    std::fs::remove_file(&tmp).ok();
                }
                b
            }
        };
        let b = Arc::new(bytes);
        self.mem.lock().unwrap().insert(key.to_string(), b.clone());
        Ok(Some(b))
    }
}

impl ObjectStore for CacheStore {
    fn store_name(&self) -> &str {
        self.inner.store_name()
    }
    fn put(&self, p: &str, d: &[u8]) -> Result<(), KoreError> {
        self.inner.put(p, d)
    }
    fn get(&self, p: &str) -> Result<Vec<u8>, KoreError> {
        match self.whole(p)? {
            Some(b) => Ok(b.to_vec()),
            None => self.inner.get(p),
        }
    }
    fn get_range(&self, p: &str, start: u64, len: usize) -> Result<Vec<u8>, KoreError> {
        if let Some((size, _)) = self.meta.get(p).copied() {
            if self.file(p).is_some() && start + len as u64 == size && self.held(p).is_none() {
                // the footer request of an object not held: one range request; kept when it is the whole object
                if start > 0 {
                    return self.inner.get_range(p, start, len);
                }
                let b = self.inner.get_range(p, 0, len)?;
                if let Some(w) = self.whole_with(p, Some(b.clone()))? {
                    return Ok(w[..].to_vec());
                }
                return Ok(b);
            }
        }
        match self.whole(p)? {
            Some(b) => {
                let s = start as usize;
                b.get(s..s + len)
                    .map(|x| x.to_vec())
                    .ok_or_else(|| KoreError::InvalidArgument(format!("range {s}+{len} past end of {p}")))
            }
            None => self.inner.get_range(p, start, len),
        }
    }
    fn object_size(&self, p: &str) -> Result<u64, KoreError> {
        match self.meta.get(p) {
            Some((s, _)) => Ok(*s),
            None => self.inner.object_size(p),
        }
    }
    fn delete(&self, p: &str) -> Result<(), KoreError> {
        self.inner.delete(p)
    }
    fn list(&self, p: &str) -> Result<Vec<kore_object_store::ObjectMeta>, KoreError> {
        self.inner.list(p)
    }
}

/// Drop the in-memory copy of an object once its scan is done.
fn forget(store: &Option<Arc<CacheStore>>, key: &str) {
    if let Some(c) = store {
        c.mem.lock().unwrap().remove(key);
    }
}

pub(crate) fn parse_filter(filter: &str) -> Result<Expr, KoreError> {
    let sql = format!("SELECT * FROM t WHERE {filter}");
    let q = kore_sql::parse_query(&sql).map_err(|e| KoreError::InvalidArgument(format!("filter: {e}")))?;
    single_table_stmt(&q).and_then(|s| s.where_clause.clone()).ok_or_else(|| {
        KoreError::InvalidArgument(format!("filter must be a plain boolean expression without subqueries: {filter}"))
    })
}

/// The output columns, in order, matched case-insensitively against `file_cols`.
fn resolve(names: &[String], file_cols: &[String], key: &str) -> Result<Vec<String>, KoreError> {
    names
        .iter()
        .map(|n| {
            file_cols
                .iter()
                .find(|c| c.eq_ignore_ascii_case(n))
                .cloned()
                .ok_or_else(|| KoreError::InvalidArgument(format!("column {n} not in {key}")))
        })
        .collect()
}

/// Keep `names` (already resolved) of `block`, in that order.
fn project(block: DataBlock, names: &[String]) -> DataBlock {
    let mut cols: Vec<Option<Column>> = block.columns.into_iter().map(Some).collect();
    let mut out = Vec::with_capacity(names.len());
    for n in names {
        if let Some(i) = cols.iter().position(|c| c.as_ref().is_some_and(|c| c.name.eq_ignore_ascii_case(n))) {
            out.push(cols[i].take().unwrap());
        }
    }
    DataBlock { columns: out, num_rows: block.num_rows }
}

struct FileOut {
    block: Option<DataBlock>,
    row_groups: usize,
    row_groups_read: usize,
    rows_read: usize,
    /// No row passed the integer-column probe: only the probe columns were read.
    probe_skipped: bool,
}

/// A value filling a whole output column of one object (a column the object does not hold).
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Fill {
    NullInt,
    NullFloat,
    NullBool,
    NullText,
    Int(i64),
    Float(f64),
    Bool(bool),
    Text(String),
}

impl Fill {
    pub(crate) fn column(&self, name: &str, n: usize) -> Column {
        use kore_core::ColumnData as D;
        let data = match self {
            Fill::NullInt => D::Int64(vec![None; n]),
            Fill::NullFloat => D::Float64(vec![None; n]),
            Fill::NullBool => D::Bool(vec![None; n]),
            Fill::NullText => D::Str(vec![None; n]),
            Fill::Int(v) => D::Int64(vec![Some(*v); n]),
            Fill::Float(v) => D::Float64(vec![Some(*v); n]),
            Fill::Bool(v) => D::Bool(vec![Some(*v); n]),
            Fill::Text(v) => D::Str(vec![Some(v.clone()); n]),
        };
        Column { name: name.to_string(), data }
    }
}

/// One table column an object is read into: its name, its field id (matched against the object's
/// Parquet field ids; by name when the object has none) and the fill used when the object lacks it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct OutField {
    pub name: String,
    pub id: Option<i32>,
    pub null: Fill,
}

/// How to read one object as part of a table whose columns are `fields` (e.g. an Iceberg data file).
#[derive(Debug, Clone)]
pub(crate) struct ObjExtra {
    /// Every column read (the output columns and the filter's), in table order.
    pub fields: Arc<Vec<OutField>>,
    /// `(index in fields, value)`: used instead of `OutField::null` when the object lacks that column.
    pub consts: Vec<(usize, Fill)>,
    /// Ascending, distinct row positions (counted over the whole object) that are not part of the table.
    pub deleted: Option<Arc<Vec<u64>>>,
}

/// Rows of the row groups `keep` (counted over them, in order) whose position is not in `del`;
/// `None` when no such row group holds a deleted position.
fn live_rows(t: &LazyParquetTable, keep: &[usize], del: &[u64]) -> Option<Vec<usize>> {
    let rows = t.row_group_rows();
    let mut start = vec![0u64; rows.len() + 1];
    for (i, r) in rows.iter().enumerate() {
        start[i + 1] = start[i] + r;
    }
    let mut out = Vec::new();
    let mut any = false;
    let mut base = 0usize;
    for &rg in keep {
        let (s, e) = (start[rg], start[rg + 1]);
        let (lo, hi) = (del.partition_point(|&p| p < s), del.partition_point(|&p| p < e));
        if lo == hi {
            out.extend(base..base + (e - s) as usize);
        } else {
            any = true;
            let mut d = lo;
            for r in s..e {
                if d < hi && del[d] == r {
                    d += 1;
                    continue;
                }
                out.push(base + (r - s) as usize);
            }
        }
        base += (e - s) as usize;
    }
    any.then_some(out)
}

/// Ascending values in both `a` and `b` (both ascending).
fn intersect_sorted(a: &[usize], b: &[usize]) -> Vec<usize> {
    let (mut i, mut j, mut out) = (0, 0, Vec::with_capacity(a.len().min(b.len())));
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                out.push(a[i]);
                i += 1;
                j += 1;
            }
        }
    }
    out
}

/// [`scan_one`] for an object read through `x`: columns matched by field id (by name when the object
/// has no field ids), absent columns filled, deleted positions dropped. Statistics pruning and the probe
/// are used only when every filter column has the same name in the object as in the table.
#[allow(clippy::too_many_arguments)]
fn scan_one_mapped(
    store: &Arc<dyn ObjectStore>,
    key: &str,
    size: u64,
    opts: &PrefixScan,
    filter: Option<&(String, Expr, HashSet<String>)>,
    force_read: bool,
    ps: &ProbeStats,
    only: Option<&[usize]>,
    x: &ObjExtra,
) -> Result<FileOut, KoreError> {
    let mut t = LazyParquetTable::open_sized(store.clone(), key, size, opts.tail_guess)?;
    let n = t.metadata().num_row_groups();
    let ids = t.field_ids();
    let has_ids = ids.iter().any(|i| i.is_some());
    // the object's column for each table column (None = absent)
    let src: Vec<Option<String>> = x
        .fields
        .iter()
        .map(|f| {
            let p = if has_ids {
                f.id.and_then(|id| ids.iter().position(|i| *i == Some(id)))
            } else {
                t.columns().iter().position(|c| c.eq_ignore_ascii_case(&f.name))
            };
            p.map(|p| t.columns()[p].clone())
        })
        .collect();
    let direct = match filter {
        Some((_, _, words)) => x.fields.iter().zip(&src).all(|(f, s)| {
            !words.contains(&f.name.to_lowercase()) || s.as_ref().is_some_and(|s| s.eq_ignore_ascii_case(&f.name))
        }),
        None => true,
    };
    let mut keep: Vec<usize> = match filter {
        Some((_, w, _)) if opts.prune && direct => row_groups_may_match(&t, w),
        _ => (0..n).collect(),
    };
    if let (Some((_, w, _)), true, true, false) = (filter, opts.prune, direct, force_read) {
        crate::pageindex::bloom_retain(&mut t, w, &mut keep)?;
    }
    if let Some(o) = only {
        keep.retain(|g| o.contains(g));
    }
    if keep.is_empty() && force_read && n > 0 {
        keep.push(0);
    }
    // a file with no row group read for its columns only: decode its (empty) schema
    if keep.is_empty() && !(force_read && n == 0) {
        return Ok(FileOut { block: None, row_groups: n, row_groups_read: 0, rows_read: 0, probe_skipped: false });
    }
    let mut read_cols: Vec<String> = Vec::new();
    for s in src.iter().flatten() {
        if !read_cols.contains(s) {
            read_cols.push(s.clone());
        }
    }
    // nothing to read but the row count: take the cheapest column and drop it
    let dummy = read_cols.is_empty();
    if dummy {
        let c = t
            .columns()
            .get(t.cheapest_column())
            .cloned()
            .ok_or_else(|| KoreError::InvalidArgument(format!("{key} has no columns")))?;
        read_cols.push(c);
    }
    // page index: only the rows (and pages) the filter may match; positions stay counted over the kept groups
    let mut paged: Option<Vec<usize>> = None;
    if let (Some((_, w, _)), true, true, false) = (filter, opts.prune, direct, force_read) {
        if let Some((k2, rows)) = crate::pageindex::page_plan(&mut t, w, &keep, &read_cols)? {
            if k2.is_empty() {
                return Ok(FileOut {
                    block: None,
                    row_groups: n,
                    row_groups_read: 0,
                    rows_read: 0,
                    probe_skipped: false,
                });
            }
            keep = k2;
            paged = Some(rows);
        }
    }
    let live = x.deleted.as_deref().and_then(|d| live_rows(&t, &keep, d));
    let page_mode = paged.is_some();
    let live = match (paged, live) {
        (Some(p), Some(l)) => Some(intersect_sorted(&p, &l)),
        (Some(p), None) => Some(p),
        (None, l) => l,
    };
    if live.as_ref().is_some_and(|l| l.is_empty()) && !force_read {
        return Ok(FileOut {
            block: None,
            row_groups: n,
            row_groups_read: keep.len(),
            rows_read: 0,
            probe_skipped: false,
        });
    }
    let rgs = if keep.len() == n { None } else { Some(&keep[..]) };
    let mut sel: Option<Vec<usize>> = live;
    let mut probed_rows = 0usize;
    if let (Some((_, w, _)), true, false, true) = (filter, opts.probe, force_read, direct) {
        if let Some((pcols, pred)) = probe_plan(&t, w, &read_cols) {
            if page_mode {
                // decode the probe columns of the selected rows only; map the passing ones back to positions
                let s = sel.take().unwrap_or_default();
                let (pb, _) = t.read_rows(Some(&pcols), rgs, Some(&s))?;
                match kore_sql::vecexpr::filter_idx(&pred, &pb) {
                    Some(ix) => {
                        ps.tries.fetch_add(1, Ordering::Relaxed);
                        if ix.is_empty() {
                            ps.skips.fetch_add(1, Ordering::Relaxed);
                            return Ok(FileOut {
                                block: None,
                                row_groups: n,
                                row_groups_read: keep.len(),
                                rows_read: pb.num_rows,
                                probe_skipped: true,
                            });
                        }
                        probed_rows = pb.num_rows;
                        sel = Some(ix.iter().map(|&i| s[i]).collect());
                    }
                    None => sel = Some(s),
                }
            } else {
                if !ps.separate() {
                    t.prefetch(&read_cols, rgs)?;
                }
                let (pb, _) = t.read(Some(&pcols), rgs)?;
                if let Some(ix) = kore_sql::vecexpr::filter_idx(&pred, &pb) {
                    ps.tries.fetch_add(1, Ordering::Relaxed);
                    let ix = match &sel {
                        Some(l) => intersect_sorted(&ix, l),
                        None => ix,
                    };
                    if ix.is_empty() {
                        ps.skips.fetch_add(1, Ordering::Relaxed);
                        return Ok(FileOut {
                            block: None,
                            row_groups: n,
                            row_groups_read: keep.len(),
                            rows_read: pb.num_rows,
                            probe_skipped: true,
                        });
                    }
                    probed_rows = pb.num_rows;
                    sel = if ix.len() < pb.num_rows { Some(ix) } else { None };
                }
            }
        }
    }
    let (block, _) = t.read_rows(Some(&read_cols), rgs, sel.as_deref())?;
    let rows_read = probed_rows.max(block.num_rows);
    let rows = block.num_rows;
    let mut have: Vec<Option<Column>> = block.columns.into_iter().map(Some).collect();
    let mut cols = Vec::with_capacity(x.fields.len());
    for (i, (f, s)) in x.fields.iter().zip(&src).enumerate() {
        let got = s.as_ref().and_then(|s| {
            let j = have.iter().position(|c| c.as_ref().is_some_and(|c| &c.name == s))?;
            // a column two table columns map to (only by name, without ids) is cloned for the second
            if src[i + 1..].iter().flatten().any(|o| o == s) {
                have[j].clone()
            } else {
                have[j].take()
            }
        });
        cols.push(match got {
            Some(mut c) => {
                c.name = f.name.clone();
                c
            }
            None => x.consts.iter().find(|(k, _)| *k == i).map(|(_, v)| v).unwrap_or(&f.null).column(&f.name, rows),
        });
    }
    let block = DataBlock { columns: cols, num_rows: rows };
    let block = match filter {
        Some((text, w, _)) => apply_filter(block, text, w, key)?,
        None => block,
    };
    let out_cols: Vec<String> = match &opts.columns {
        Some(c) => resolve(c, &x.fields.iter().map(|f| f.name.clone()).collect::<Vec<_>>(), key)?,
        None => x.fields.iter().map(|f| f.name.clone()).collect(),
    };
    Ok(FileOut {
        block: Some(project(block, &out_cols)),
        row_groups: n,
        row_groups_read: keep.len(),
        rows_read,
        probe_skipped: false,
    })
}

/// The AND-parts of `w` that read only integer columns of `t` (e.g. `ItemId IN (..)`), with those columns.
/// Reading just these columns first decides cheaply whether an object holds any matching row.
/// None = no such part, or it would read every column anyway.
fn probe_plan(t: &LazyParquetTable, w: &Expr, read_cols: &[String]) -> Option<(Vec<String>, Expr)> {
    use arrow_schema::DataType as A;
    let types = t.arrow_types()?;
    let is_int = |d: &A| matches!(d, A::Int8 | A::Int16 | A::Int32 | A::Int64 | A::UInt8 | A::UInt16 | A::UInt32);
    let mut conj = Vec::new();
    kore_sql::rewrite::split_conjuncts(w, &mut conj);
    let (mut cols, mut keep): (Vec<String>, Vec<Expr>) = (Vec::new(), Vec::new());
    for c in conj {
        let mut refs = Vec::new();
        if !kore_sql::rewrite::referenced_cols(&c, &mut refs) || refs.is_empty() {
            continue;
        }
        let mine: Option<Vec<String>> = refs
            .iter()
            .map(|r| {
                let bare = r.rsplit('.').next().unwrap_or(r);
                let i = t.columns().iter().position(|n| n == bare)?;
                is_int(types.get(i)?).then(|| t.columns()[i].clone())
            })
            .collect();
        if let Some(m) = mine {
            for x in m {
                if !cols.contains(&x) {
                    cols.push(x);
                }
            }
            keep.push(c);
        }
    }
    if keep.is_empty() || cols.len() >= read_cols.len() {
        return None;
    }
    Some((cols, kore_sql::rewrite::and_all(keep)?))
}

/// Rows of `block` that make `w` TRUE: the engine's vectorised evaluator, else a SQL query (same semantics).
fn apply_filter(block: DataBlock, text: &str, w: &Expr, key: &str) -> Result<DataBlock, KoreError> {
    if let Some(ix) = kore_sql::vecexpr::filter_idx(w, &block) {
        return Ok(if ix.len() == block.num_rows { block } else { block.select_rows(&ix) });
    }
    let mut ctx = KqlContext::new();
    ctx.register("t", block);
    let res = if text.is_empty() {
        // a part of a split filter (Hive layouts): no text of its own, run the parsed expression
        let mut q = kore_sql::parse_query("SELECT * FROM t")?;
        if let Some(b) = q.body.as_mut() {
            b.where_clause = Some(w.clone());
        }
        kore_sql::execute_query(&q, &ctx)
    } else {
        kore_sql::query(&format!("SELECT * FROM t WHERE {text}"), &ctx)
    };
    let mut b = res.map_err(|e| KoreError::InvalidArgument(format!("filter on {key}: {e}")))?;
    // `SELECT * FROM t` labels columns `t.<name>`; give back the object's own names
    for c in &mut b.columns {
        if let Some(n) = c.name.strip_prefix("t.") {
            c.name = n.to_string();
        }
    }
    Ok(b)
}

/// Shared by the workers of one scan: how often the probe rejected a whole object.
#[derive(Default)]
struct ProbeStats {
    tries: AtomicUsize,
    skips: AtomicUsize,
}

impl ProbeStats {
    /// Probe with its own read (cheap when objects are often rejected) until 64 objects show that most objects
    /// match; then fetch every needed chunk at once and probe from memory (no byte is fetched twice).
    fn separate(&self) -> bool {
        let t = self.tries.load(Ordering::Relaxed);
        t < 64 || self.skips.load(Ordering::Relaxed) * 2 >= t
    }
}

fn scan_one(
    store: &Arc<dyn ObjectStore>,
    key: &str,
    size: u64,
    opts: &PrefixScan,
    filter: Option<&(String, Expr, HashSet<String>)>,
    force_read: bool,
    ps: &ProbeStats,
    only: Option<&[usize]>,
) -> Result<FileOut, KoreError> {
    let mut t = LazyParquetTable::open_sized(store.clone(), key, size, opts.tail_guess)?;
    let n = t.metadata().num_row_groups();
    let mut keep: Vec<usize> = match filter {
        Some((_, w, _)) if opts.prune => row_groups_may_match(&t, w),
        _ => (0..n).collect(),
    };
    if let (Some((_, w, _)), true, false) = (filter, opts.prune, force_read) {
        crate::pageindex::bloom_retain(&mut t, w, &mut keep)?;
    }
    if let Some(o) = only {
        keep.retain(|g| o.contains(g));
    }
    if keep.is_empty() && force_read && n > 0 {
        keep.push(0);
    }
    // a file with no row group read for its columns only: decode its (empty) schema
    if keep.is_empty() && !(force_read && n == 0) {
        return Ok(FileOut { block: None, row_groups: n, row_groups_read: 0, rows_read: 0, probe_skipped: false });
    }
    let out_cols = match &opts.columns {
        Some(c) => resolve(c, t.columns(), key)?,
        None => t.columns().to_vec(),
    };
    let mut read_cols = out_cols.clone();
    if let Some((_, _, words)) = filter {
        for c in t.columns() {
            if words.contains(&c.to_lowercase()) && !read_cols.iter().any(|r| r.eq_ignore_ascii_case(c)) {
                read_cols.push(c.clone());
            }
        }
    }
    // page index: only the rows (and pages) the filter may match
    let mut sel: Option<Vec<usize>> = None;
    if let (Some((_, w, _)), true, false) = (filter, opts.prune, force_read) {
        if let Some((k2, rows)) = crate::pageindex::page_plan(&mut t, w, &keep, &read_cols)? {
            if k2.is_empty() {
                return Ok(FileOut {
                    block: None,
                    row_groups: n,
                    row_groups_read: 0,
                    rows_read: 0,
                    probe_skipped: false,
                });
            }
            keep = k2;
            sel = Some(rows);
        }
    }
    let page_mode = sel.is_some();
    let rgs = if keep.len() == n { None } else { Some(&keep[..]) };
    // probe: decode the filter's integer columns, then the other columns only for the rows that pass them
    let mut probed_rows = 0usize;
    if let (Some((_, w, _)), true, false) = (filter, opts.probe, force_read) {
        if let Some((pcols, pred)) = probe_plan(&t, w, &read_cols) {
            if !page_mode && !ps.separate() {
                t.prefetch(&read_cols, rgs)?;
            }
            let (pb, _) = t.read_rows(Some(&pcols), rgs, sel.as_deref())?;
            if let Some(ix) = kore_sql::vecexpr::filter_idx(&pred, &pb) {
                ps.tries.fetch_add(1, Ordering::Relaxed);
                if ix.is_empty() {
                    ps.skips.fetch_add(1, Ordering::Relaxed);
                    return Ok(FileOut {
                        block: None,
                        row_groups: n,
                        row_groups_read: keep.len(),
                        rows_read: pb.num_rows,
                        probe_skipped: true,
                    });
                }
                probed_rows = pb.num_rows;
                sel = match sel.take() {
                    Some(s) => Some(ix.iter().map(|&i| s[i]).collect()),
                    None => {
                        if ix.len() < pb.num_rows {
                            Some(ix)
                        } else {
                            None
                        }
                    }
                };
            }
        }
    }
    let (block, _) = t.read_rows(Some(&read_cols), rgs, sel.as_deref())?;
    let rows_read = probed_rows.max(block.num_rows);
    let block = match filter {
        Some((text, w, _)) => apply_filter(block, text, w, key)?,
        None => block,
    };
    Ok(FileOut {
        block: Some(project(block, &out_cols)),
        row_groups: n,
        row_groups_read: keep.len(),
        rows_read,
        probe_skipped: false,
    })
}

/// Scan every `.parquet` object under `prefix` of `store`.
pub fn scan_parquet_prefix(
    store: Arc<dyn ObjectStore>,
    prefix: &str,
    opts: &PrefixScan,
) -> Result<(DataBlock, PrefixScanReport), KoreError> {
    scan_parquet_prefixes(store, &[prefix.to_string()], opts)
}

/// `name=value` directories of `key`, outermost first.
fn hive_values(key: &str) -> Vec<(String, String)> {
    let parts: Vec<&str> = key.split(['/', '\\']).collect();
    parts[..parts.len().saturating_sub(1)]
        .iter()
        .filter_map(|p| p.split_once('=').filter(|(k, _)| !k.is_empty()).map(|(k, v)| (k.to_string(), v.to_string())))
        .collect()
}

/// Every `.parquet` object (size > 0) under each prefix: prefixes listed in parallel, duplicates dropped,
/// prefix order then key order. A local directory is listed with its sub-directories, as an object-store
/// prefix listing is (unless `kore_sql::testing::no_local_recurse`).
pub(crate) fn list_prefixes(
    store: &Arc<dyn ObjectStore>,
    prefixes: &[String],
) -> Result<Vec<kore_object_store::ObjectMeta>, KoreError> {
    list_prefixes_pruned(store, prefixes, None)
}

/// A test on directory keys (one answer per key): false = nothing under that directory can be needed.
type KeepDir<'a> = &'a (dyn Fn(&[String]) -> Vec<bool> + Sync);

/// [`list_prefixes`]; local sub-directories that `keep_dir` rejects are not listed.
fn list_prefixes_pruned(
    store: &Arc<dyn ObjectStore>,
    prefixes: &[String],
    keep_dir: Option<KeepDir>,
) -> Result<Vec<kore_object_store::ObjectMeta>, KoreError> {
    let lists: Vec<Result<Vec<kore_object_store::ObjectMeta>, KoreError>> = std::thread::scope(|s| {
        let hs: Vec<_> = prefixes
            .iter()
            .map(|p| {
                let st = store.clone();
                s.spawn(move || st.list(p))
            })
            .collect();
        hs.into_iter()
            .map(|h| h.join().unwrap_or_else(|_| Err(KoreError::InvalidArgument("list thread panicked".into()))))
            .collect()
    });
    let recurse = store.store_name() == "local" && !kore_sql::testing::no_local_recurse();
    let mut listed: Vec<kore_object_store::ObjectMeta> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for l in lists {
        let l = if recurse { expand_local_dirs(store, l?, keep_dir)? } else { l? };
        let mut part: Vec<kore_object_store::ObjectMeta> = l
            .into_iter()
            .filter(|o| o.path.to_ascii_lowercase().ends_with(".parquet") && o.size_bytes > 0)
            .filter(|o| seen.insert(o.path.clone()))
            .collect();
        part.sort_by(|a, b| a.path.cmp(&b.path));
        listed.extend(part);
    }
    Ok(listed)
}

/// Replace the directories among `entries` (a local listing) by their contents, level by level, each level's
/// directories listed in parallel. Directories `keep_dir` rejects are dropped. At most 32 levels.
fn expand_local_dirs(
    store: &Arc<dyn ObjectStore>,
    entries: Vec<kore_object_store::ObjectMeta>,
    keep_dir: Option<KeepDir>,
) -> Result<Vec<kore_object_store::ObjectMeta>, KoreError> {
    let mut out = Vec::new();
    let mut dirs: Vec<String> = Vec::new();
    let sort = |es: Vec<kore_object_store::ObjectMeta>,
                dirs: &mut Vec<String>,
                out: &mut Vec<kore_object_store::ObjectMeta>| {
        let mut found = Vec::new();
        for e in es {
            if std::path::Path::new(&e.path).is_dir() {
                found.push(e.path);
            } else {
                out.push(e);
            }
        }
        match keep_dir {
            Some(f) => {
                let k = f(&found);
                dirs.extend(found.into_iter().zip(k).filter(|x| x.1).map(|x| x.0));
            }
            None => dirs.extend(found),
        }
    };
    sort(entries, &mut dirs, &mut out);
    for _ in 0..32 {
        if dirs.is_empty() {
            break;
        }
        let per = dirs.len().div_ceil(16).max(1);
        let level: Vec<Result<Vec<kore_object_store::ObjectMeta>, KoreError>> = std::thread::scope(|s| {
            let hs: Vec<_> = dirs
                .chunks(per)
                .map(|c| {
                    s.spawn(move || {
                        let mut v = Vec::new();
                        for d in c {
                            v.extend(store.list(d)?);
                        }
                        Ok(v)
                    })
                })
                .collect();
            hs.into_iter()
                .map(|h| h.join().unwrap_or_else(|_| Err(KoreError::InvalidArgument("list thread panicked".into()))))
                .collect()
        });
        let mut next = Vec::new();
        for l in level {
            sort(l?, &mut next, &mut out);
        }
        dirs = next;
    }
    Ok(out)
}

/// The filter of a scan over a Hive layout, split by the `name=value` directory columns it names.
struct HivePlan {
    /// AND-parts naming only directory columns, with those names: decided per directory / object.
    dir_parts: Vec<(Vec<String>, Expr)>,
    /// AND-parts naming no directory column: given to the file reader (statistics, probe, exact filter).
    file: Option<Expr>,
    /// Every AND-part naming a directory column: applied to the final rows (directory columns added).
    post: Expr,
    /// File columns `post` reads.
    post_cols: Vec<String>,
}

fn bare(c: &str) -> &str {
    c.rsplit('.').next().unwrap_or(c)
}

/// Split `w` by the directory keys `keys` (lower case). None when `w` names none of them, or a part's columns
/// cannot be listed.
fn hive_plan(w: &Expr, keys: &HashSet<String>) -> Option<HivePlan> {
    let mut conj = Vec::new();
    kore_sql::rewrite::split_conjuncts(w, &mut conj);
    let (mut dir_parts, mut file, mut post, mut post_cols) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for c in conj {
        let mut refs = Vec::new();
        if !kore_sql::rewrite::referenced_cols(&c, &mut refs) {
            return None;
        }
        let refs: Vec<String> = refs.iter().map(|r| bare(r).to_string()).collect();
        let n_dir = refs.iter().filter(|r| keys.contains(&r.to_lowercase())).count();
        if n_dir == 0 {
            file.push(c);
            continue;
        }
        if n_dir == refs.len() {
            dir_parts.push((refs, c.clone()));
        } else {
            for r in refs.iter().filter(|r| !keys.contains(&r.to_lowercase())) {
                if !post_cols.iter().any(|p: &String| p.eq_ignore_ascii_case(r)) {
                    post_cols.push(r.clone());
                }
            }
        }
        post.push(c);
    }
    Some(HivePlan {
        dir_parts,
        file: kore_sql::rewrite::and_all(file),
        post: kore_sql::rewrite::and_all(post)?,
        post_cols,
    })
}

/// Per key (its `name=value` directories in `vals`): false when a directory-only AND-part whose columns all appear
/// among them is not TRUE for those values (text, as the added columns hold them). Each AND-part is evaluated once
/// over the distinct value tuples of all keys. Unknown columns or an evaluation error keep the key.
fn dirs_may_match(plan: &HivePlan, vals: &[Vec<(String, String)>]) -> Vec<bool> {
    let mut keep = vec![true; vals.len()];
    for (refs, c) in &plan.dir_parts {
        let mut names: Vec<&String> = Vec::new();
        for r in refs {
            if !names.iter().any(|n| n.eq_ignore_ascii_case(r)) {
                names.push(r);
            }
        }
        let mut tuples: Vec<Vec<String>> = Vec::new();
        let mut index: std::collections::HashMap<Vec<String>, usize> = std::collections::HashMap::new();
        let mut of_key: Vec<Option<usize>> = Vec::with_capacity(vals.len());
        for (i, v) in vals.iter().enumerate() {
            if !keep[i] {
                of_key.push(None);
                continue;
            }
            let t: Option<Vec<String>> = names
                .iter()
                .map(|r| v.iter().find(|(k, _)| k.eq_ignore_ascii_case(r)).map(|(_, x)| x.clone()))
                .collect();
            of_key.push(t.map(|t| {
                let n = tuples.len();
                *index.entry(t.clone()).or_insert_with(|| {
                    tuples.push(t);
                    n
                })
            }));
        }
        if tuples.is_empty() {
            continue;
        }
        let mut cols: Vec<Column> = names
            .iter()
            .enumerate()
            .map(|(j, r)| Column {
                name: (*r).clone(),
                data: kore_core::ColumnData::Str(tuples.iter().map(|t| Some(t[j].clone())).collect()),
            })
            .collect();
        cols.push(Column {
            name: "__kore_tuple".into(),
            data: kore_core::ColumnData::Int64((0..tuples.len() as i64).map(Some).collect()),
        });
        let Ok(b) = apply_filter(DataBlock { columns: cols, num_rows: tuples.len() }, "", c, "directory") else {
            continue;
        };
        let mut pass = vec![false; tuples.len()];
        if let Some(Column { data: kore_core::ColumnData::Int64(ids), .. }) =
            b.columns.iter().find(|c| c.name.ends_with("__kore_tuple"))
        {
            for t in ids.iter().flatten() {
                if let Some(p) = pass.get_mut(*t as usize) {
                    *p = true;
                }
            }
        } else {
            continue;
        }
        for (i, t) in of_key.iter().enumerate() {
            if let Some(t) = t {
                if !pass[*t] {
                    keep[i] = false;
                }
            }
        }
    }
    keep
}

/// Scan every `.parquet` object under each of `prefixes` as one table: the prefixes are listed in parallel and
/// all their objects share one work queue (no pause between prefixes). Rows come in prefix order, then key order.
pub fn scan_parquet_prefixes(
    store: Arc<dyn ObjectStore>,
    prefixes: &[String],
    opts: &PrefixScan,
) -> Result<(DataBlock, PrefixScanReport), KoreError> {
    let t0 = Instant::now();
    if opts.hive_partitions && !kore_sql::testing::no_hive_prune() {
        if let Some(f) = opts.filter.as_deref().filter(|f| !f.trim().is_empty()) {
            return scan_hive(store, prefixes, opts, f, t0);
        }
    }
    let listed = list_prefixes(&store, prefixes)?;
    if listed.is_empty() {
        return Err(KoreError::InvalidArgument(format!("no .parquet objects under {}", prefixes.join(", "))));
    }
    let work: Vec<Work> = listed.iter().map(|o| (o.path.clone(), o.size_bytes as u64, None)).collect();
    let rep =
        PrefixScanReport { prefixes: prefixes.len(), list_ms: t0.elapsed().as_secs_f64() * 1e3, ..Default::default() };
    scan_objects(store, &listed, work, opts, rep)
}

/// [`scan_parquet_prefixes`] with `hive_partitions` and a filter: the filter may name directory columns. Its
/// directory-only AND-parts skip directories while listing and objects before they are opened; the parts naming no
/// directory column go to the file reader; the parts naming a directory column are applied to the final rows. The
/// result equals the filter applied to the full table with the directory columns (text) added.
fn scan_hive(
    store: Arc<dyn ObjectStore>,
    prefixes: &[String],
    opts: &PrefixScan,
    filter: &str,
    t0: Instant,
) -> Result<(DataBlock, PrefixScanReport), KoreError> {
    let w = parse_filter(filter)?;
    let mut refs = Vec::new();
    let names: HashSet<String> = if kore_sql::rewrite::referenced_cols(&w, &mut refs) {
        refs.iter().map(|r| bare(r).to_lowercase()).collect()
    } else {
        HashSet::new()
    };
    // candidate directory keys: every column the filter names; a directory `k=v` with another k is never pruned
    let cand = hive_plan(&w, &names);
    let keep = |keys: &[String]| -> Vec<bool> {
        match cand.as_ref() {
            Some(p) => dirs_may_match(p, &keys.iter().map(|k| hive_values(&format!("{k}/x"))).collect::<Vec<_>>()),
            None => vec![true; keys.len()],
        }
    };
    let mut listed = match &cand {
        Some(_) => list_prefixes_pruned(&store, prefixes, Some(&keep))?,
        None => list_prefixes(&store, prefixes)?,
    };
    if listed.is_empty() && cand.is_some() {
        listed = list_prefixes(&store, prefixes)?; // every directory pruned: one object still gives the columns
    }
    let mut plan: Option<HivePlan> = None;
    if let Some(first) = listed.first() {
        // the directory keys of the layout; a key that is also a file column is the file's (no pruning on it)
        let mut keys: HashSet<String> = hive_values(&first.path).into_iter().map(|(k, _)| k.to_lowercase()).collect();
        let t = LazyParquetTable::open_sized(store.clone(), &first.path, first.size_bytes as u64, opts.tail_guess)?;
        let shadowed =
            t.columns().iter().any(|c| keys.contains(&c.to_lowercase()) && names.contains(&c.to_lowercase()));
        keys.retain(|k| !t.columns().iter().any(|c| c.eq_ignore_ascii_case(k)));
        if shadowed {
            listed = list_prefixes(&store, prefixes)?; // a pruned directory may hold rows of the file column
        }
        plan = hive_plan(&w, &keys);
    }
    if listed.is_empty() {
        return Err(KoreError::InvalidArgument(format!("no .parquet objects under {}", prefixes.join(", "))));
    }
    let Some(plan) = plan else {
        // the filter names no directory column: the ordinary scan
        let work: Vec<Work> = listed.iter().map(|o| (o.path.clone(), o.size_bytes as u64, None)).collect();
        let rep = PrefixScanReport {
            prefixes: prefixes.len(),
            list_ms: t0.elapsed().as_secs_f64() * 1e3,
            ..Default::default()
        };
        return scan_objects(store, &listed, work, opts, rep);
    };
    let n_listed = listed.len();
    let first = listed[0].clone();
    let ok = dirs_may_match(&plan, &listed.iter().map(|o| hive_values(&o.path)).collect::<Vec<_>>());
    let mut ok = ok.into_iter();
    listed.retain(|_| ok.next().unwrap_or(true));
    let pruned = n_listed - listed.len();
    if listed.is_empty() {
        listed.push(first);
    } // keeps the columns; `post` drops its rows
    let work: Vec<Work> = listed.iter().map(|o| (o.path.clone(), o.size_bytes as u64, None)).collect();
    let rep =
        PrefixScanReport { prefixes: prefixes.len(), list_ms: t0.elapsed().as_secs_f64() * 1e3, ..Default::default() };
    // read the requested columns plus those `post` needs; the file filter is the parts without directory columns
    let keys: Vec<String> = hive_values(&listed[0].path).into_iter().map(|(k, _)| k).collect();
    let is_key = |c: &str| keys.iter().any(|k| k.eq_ignore_ascii_case(c));
    let mut extra: Vec<String> = Vec::new();
    let columns = opts.columns.as_ref().map(|cs| {
        let mut v: Vec<String> = cs.iter().filter(|c| !is_key(c)).cloned().collect();
        for p in &plan.post_cols {
            if !v.iter().any(|c| c.eq_ignore_ascii_case(p)) {
                v.push(p.clone());
                extra.push(p.clone());
            }
        }
        v
    });
    let inner = PrefixScan { columns, filter: None, ..opts.clone() };
    let (block, mut rep) = scan_objects_split(store, &listed, work, &inner, plan.file.as_ref(), rep)?;
    rep.objects += pruned;
    rep.objects_skipped += pruned;
    let block = apply_filter(block, "", &plan.post, "the directory columns")?;
    let block = if extra.is_empty() {
        block
    } else {
        let keepc: Vec<String> = block.columns.iter().map(|c| c.name.clone()).filter(|n| !extra.contains(n)).collect();
        project(block, &keepc)
    };
    rep.rows_out = block.num_rows;
    Ok((block, rep))
}

/// One object to scan: key, size, and the row groups to consider (`None` = all).
pub(crate) type Work = (String, u64, Option<Vec<usize>>);

/// Scan `work` as one table (shared queue, `opts.threads` workers). `listed` gives the modified times for the
/// cache. `rep` arrives with the listing numbers filled in.
pub(crate) fn scan_objects(
    store: Arc<dyn ObjectStore>,
    listed: &[kore_object_store::ObjectMeta],
    work: Vec<Work>,
    opts: &PrefixScan,
    rep: PrefixScanReport,
) -> Result<(DataBlock, PrefixScanReport), KoreError> {
    scan_objects_ext(store, listed, work, None, opts, rep)
}

/// [`scan_objects`] where object `i` is read through `extras[i]` when given ([`scan_one_mapped`]).
pub(crate) fn scan_objects_ext(
    store: Arc<dyn ObjectStore>,
    listed: &[kore_object_store::ObjectMeta],
    work: Vec<Work>,
    extras: Option<&[ObjExtra]>,
    opts: &PrefixScan,
    rep: PrefixScanReport,
) -> Result<(DataBlock, PrefixScanReport), KoreError> {
    let filter = match &opts.filter {
        Some(f) if !f.trim().is_empty() => Some((f.clone(), parse_filter(f)?, sql_words(f))),
        _ => None,
    };
    scan_objects_inner(store, listed, work, extras, opts, filter, rep)
}

/// [`scan_objects`] with the filter given as a parsed expression (`opts.filter` is ignored).
fn scan_objects_split(
    store: Arc<dyn ObjectStore>,
    listed: &[kore_object_store::ObjectMeta],
    work: Vec<Work>,
    opts: &PrefixScan,
    filter: Option<&Expr>,
    rep: PrefixScanReport,
) -> Result<(DataBlock, PrefixScanReport), KoreError> {
    let filter = filter.map(|w| {
        let mut refs = Vec::new();
        kore_sql::rewrite::referenced_cols(w, &mut refs);
        (String::new(), w.clone(), refs.iter().map(|r| bare(r).to_lowercase()).collect::<HashSet<String>>())
    });
    scan_objects_inner(store, listed, work, None, opts, filter, rep)
}

#[allow(clippy::type_complexity)]
fn scan_objects_inner(
    store: Arc<dyn ObjectStore>,
    listed: &[kore_object_store::ObjectMeta],
    work: Vec<Work>,
    extras: Option<&[ObjExtra]>,
    opts: &PrefixScan,
    filter: Option<(String, Expr, HashSet<String>)>,
    mut rep: PrefixScanReport,
) -> Result<(DataBlock, PrefixScanReport), KoreError> {
    let objs = work;
    if extras.is_some_and(|x| x.len() != objs.len()) {
        return Err(KoreError::InvalidArgument("one read plan per object is needed".into()));
    }
    let one = |cstore: &Arc<dyn ObjectStore>,
               i: usize,
               f: Option<&(String, Expr, HashSet<String>)>,
               force: bool,
               ps: &ProbeStats,
               only: Option<&[usize]>| {
        let (key, size, _) = &objs[i];
        match extras {
            Some(x) => scan_one_mapped(cstore, key, *size, opts, f, force, ps, only, &x[i]),
            None => scan_one(cstore, key, *size, opts, f, force, ps, only),
        }
    };
    rep.objects = objs.len();
    rep.objects_bytes = objs.iter().map(|o| o.1).sum();
    if objs.is_empty() {
        return Err(KoreError::InvalidArgument("no object to scan".into()));
    }
    let counting = Arc::new(Counting { inner: store, requests: AtomicUsize::new(0), bytes: AtomicUsize::new(0) });
    let cache: Option<Arc<CacheStore>> = opts.cache_dir.as_ref().map(|dir| {
        Arc::new(CacheStore {
            inner: counting.clone(),
            dir: dir.clone(),
            max: opts.cache_max_object,
            meta: listed
                .iter()
                .filter_map(|o| o.modified.map(|m| (o.path.clone(), (o.size_bytes as u64, m))))
                .collect(),
            hits: AtomicUsize::new(0),
            writes: AtomicUsize::new(0),
            mem: Mutex::new(std::collections::HashMap::new()),
        })
    });
    let cstore: Arc<dyn ObjectStore> = match &cache {
        Some(c) => c.clone(),
        None => counting.clone(),
    };

    let t1 = Instant::now();
    let next = AtomicUsize::new(0);
    let probe_stats = ProbeStats::default();
    let results: Mutex<Vec<(usize, FileOut)>> = Mutex::new(Vec::with_capacity(objs.len()));
    let first_err: Mutex<Option<KoreError>> = Mutex::new(None);
    let threads = opts.threads.clamp(1, 1024).min(objs.len());
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| loop {
                if first_err.lock().map(|e| e.is_some()).unwrap_or(true) {
                    return;
                }
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= objs.len() {
                    return;
                }
                let (key, _, only) = &objs[i];
                let r = one(&cstore, i, filter.as_ref(), false, &probe_stats, only.as_deref());
                forget(&cache, key);
                match r {
                    Ok(o) => results.lock().unwrap().push((i, o)),
                    Err(e) => {
                        first_err.lock().unwrap().get_or_insert(e);
                        return;
                    }
                }
            });
        }
    });
    if let Some(e) = first_err.into_inner().unwrap() {
        return Err(e);
    }
    let mut results = results.into_inner().unwrap();
    results.sort_by_key(|r| r.0);

    let mut blocks = Vec::new();
    for (i, o) in results {
        rep.files.push(FileRead {
            key: objs[i].0.clone(),
            size: objs[i].1,
            row_groups: o.row_groups,
            row_groups_read: o.row_groups_read,
            rows_read: o.rows_read,
            rows_out: o.block.as_ref().map_or(0, |b| b.num_rows),
        });
        rep.row_groups += o.row_groups;
        rep.row_groups_read += o.row_groups_read;
        rep.rows_read += o.rows_read;
        if o.probe_skipped {
            rep.objects_probe_skipped += 1;
        }
        match o.block {
            Some(b) => blocks.push((i, b)),
            None => rep.objects_skipped += 1,
        }
    }
    if blocks.is_empty() {
        // every object was skipped: read one row group of the first object so the
        // empty result still has the right columns
        let o = one(&cstore, 0, filter.as_ref(), true, &probe_stats, None)?;
        rep.rows_read += o.rows_read;
        blocks
            .push((0, o.block.ok_or_else(|| KoreError::InvalidArgument(format!("{} has no row groups", objs[0].0)))?));
    }
    let names: Vec<String> = blocks[0].1.columns.iter().map(|c| c.name.clone()).collect();
    let hive_names: Vec<String> = if opts.hive_partitions {
        hive_values(&objs[blocks[0].0].0)
            .into_iter()
            .map(|(k, _)| k)
            .filter(|k| !names.iter().any(|n| n.eq_ignore_ascii_case(k)))
            .collect()
    } else {
        Vec::new()
    };
    let first_i = blocks[0].0;
    let blocks = blocks
        .into_iter()
        .map(|(i, b)| {
            let have: Vec<String> = b.columns.iter().map(|c| c.name.clone()).collect();
            if have.len() != names.len() || !names.iter().all(|n| have.iter().any(|h| h.eq_ignore_ascii_case(n))) {
                return Err(KoreError::SchemaMismatch(format!(
                    "{} has columns {have:?}, {} has {names:?}",
                    objs[i].0, objs[first_i].0
                )));
            }
            let mut b = project(b, &names);
            if !hive_names.is_empty() {
                let vals = hive_values(&objs[i].0);
                for h in &hive_names {
                    let v = vals.iter().find(|(k, _)| k == h).map(|(_, v)| v.clone());
                    if v.is_none() {
                        return Err(KoreError::SchemaMismatch(format!("{} has no {h}= directory", objs[i].0)));
                    }
                    b.columns.push(Column { name: h.clone(), data: kore_core::ColumnData::Str(vec![v; b.num_rows]) });
                }
            }
            Ok(b)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let block = text_dicts(DataBlock::concat(blocks)?);
    rep.rows_out = block.num_rows;
    rep.requests = counting.requests.load(Ordering::Relaxed);
    rep.bytes_fetched = counting.bytes.load(Ordering::Relaxed) as u64;
    rep.scan_ms = t1.elapsed().as_secs_f64() * 1e3;
    if let Some(c) = &cache {
        rep.cache_hits = c.hits.load(Ordering::Relaxed);
        rep.cache_writes = c.writes.load(Ordering::Relaxed);
    }
    Ok((block, rep))
}

/// Objects are read one by one, so a text column of many small objects arrives as plain text (each object is
/// below the dictionary threshold) or as a mix that `concat` turns into plain text. Apply the reader's
/// dictionary rule (kore_core::dict, docs/TEXT_STORAGE.md) to the whole column once.
fn text_dicts(mut block: DataBlock) -> DataBlock {
    std::thread::scope(|s| {
        for c in block.columns.iter_mut() {
            s.spawn(move || {
                if let kore_core::ColumnData::Str(v) = &c.data {
                    let max = kore_core::dict::dict_max_distinct(v.len());
                    if let Some(d) = kore_core::dict::dict_encode(v.len(), max, |i| v[i].as_deref()) {
                        c.data = d;
                    }
                }
            });
        }
    });
    block
}

#[cfg(test)]
mod tests {
    use super::*;
    use kore_core::ColumnData;
    use kore_object_store::LocalStore;

    /// 5 objects; object k holds ItemId k*1000 .. k*1000+199 in 2 row groups of
    /// 100 rows, so a list of ids touches known objects and row groups only.
    fn fixture(tag: &str) -> std::path::PathBuf {
        use arrow_array::{ArrayRef, Float64Array, Int64Array, RecordBatch, StringArray};
        let dir = std::env::temp_dir().join(format!("kore_scan_{tag}"));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        for k in 0..5i64 {
            let ids: Int64Array = (0..200).map(|i| Some(k * 1000 + i)).collect();
            let amt: Float64Array =
                (0..200).map(|i| if i % 9 == 4 { None } else { Some((k * 1000 + i) as f64 * 1.25) }).collect();
            let d: StringArray = (0..200).map(|i| Some(format!("2025-12-{:02}", 1 + i % 28))).collect();
            let cols: Vec<(&str, ArrayRef)> =
                vec![("ItemId", Arc::new(ids)), ("Amount", Arc::new(amt)), ("EventDate", Arc::new(d))];
            let b = RecordBatch::try_from_iter(cols).unwrap();
            let props =
                parquet::file::properties::WriterProperties::builder().set_max_row_group_row_count(Some(100)).build();
            let f = std::fs::File::create(dir.join(format!("part-{k:05}.snappy.parquet"))).unwrap();
            let mut w = parquet::arrow::ArrowWriter::try_new(f, b.schema(), Some(props)).unwrap();
            w.write(&b).unwrap();
            w.close().unwrap();
        }
        std::fs::write(dir.join("_SUCCESS"), b"").unwrap();
        dir
    }

    /// The same query over every object loaded in full.
    fn reference(dir: &std::path::Path, select: &str, filter: Option<&str>) -> DataBlock {
        let mut files: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "parquet"))
            .collect();
        files.sort();
        let all =
            DataBlock::concat(files.iter().map(|p| kore_parquet::ParquetReader::new(p).read().unwrap()).collect())
                .unwrap();
        let mut ctx = KqlContext::new();
        ctx.register("t", all);
        let w = filter.map(|f| format!(" WHERE {f}")).unwrap_or_default();
        kore_sql::query(&format!("SELECT {select} FROM t{w}"), &ctx).unwrap()
    }

    fn rows(b: &DataBlock) -> Vec<String> {
        let mut v: Vec<String> = (0..b.num_rows)
            .map(|r| {
                b.select_rows(&[r])
                    .columns
                    .iter()
                    .map(|c| match &c.data {
                        ColumnData::Float64(x) => format!("F{:?}", x[0].map(f64::to_bits)),
                        other => format!("{other:?}"),
                    })
                    .collect::<Vec<_>>()
                    .join("|")
            })
            .collect();
        v.sort();
        v
    }

    fn names(b: &DataBlock) -> Vec<String> {
        b.columns.iter().map(|c| c.name.strip_prefix("t.").unwrap_or(&c.name).to_string()).collect()
    }

    fn scan(dir: &std::path::Path, o: &PrefixScan) -> (DataBlock, PrefixScanReport) {
        scan_parquet_prefix(Arc::new(LocalStore::new(dir)), "", o).unwrap()
    }

    #[test]
    fn test_s1_in_list_reads_only_matching_objects_and_row_groups() {
        let dir = fixture("s1");
        let f = "ItemId IN (1005, 3150)";
        let o = PrefixScan { filter: Some(f.into()), threads: 4, ..Default::default() };
        let (b, r) = scan(&dir, &o);
        let want = reference(&dir, "*", Some(f));
        assert_eq!(names(&b), names(&want));
        assert_eq!(rows(&b), rows(&want));
        assert_eq!(b.num_rows, 2);
        assert_eq!((r.objects, r.objects_skipped, r.row_groups, r.row_groups_read), (5, 3, 10, 2));
        assert_eq!((r.rows_read, r.rows_out), (200, 2));
    }

    #[test]
    fn test_s2_pruning_on_equals_off_and_full_load() {
        let dir = fixture("s2");
        for f in [
            "ItemId IN (5, 1999, 4100)",
            "ItemId BETWEEN 2150 AND 3050",
            "ItemId >= 4190 OR ItemId < 3",
            "EventDate = '2025-12-05' AND ItemId < 2000",
            "Amount IS NULL AND ItemId > 3000",
            "ItemId % 97 = 1",
        ] {
            let on = PrefixScan { filter: Some(f.into()), ..Default::default() };
            let off = PrefixScan { prune: false, ..on.clone() };
            let (a, ra) = scan(&dir, &on);
            let (b, rb) = scan(&dir, &off);
            let want = reference(&dir, "*", Some(f));
            assert_eq!(rows(&a), rows(&want), "pruned: {f}");
            assert_eq!(rows(&b), rows(&want), "unpruned: {f}");
            assert_eq!(rb.row_groups_read, 10, "{f}");
            assert!(ra.row_groups_read <= rb.row_groups_read, "{f}");
        }
    }

    #[test]
    fn test_s3_columns_projection_case_insensitive_and_order() {
        let dir = fixture("s3");
        let o = PrefixScan {
            columns: Some(vec!["amount".into(), "ITEMID".into()]),
            filter: Some("EventDate = '2025-12-07'".into()),
            ..Default::default()
        };
        let (b, r) = scan(&dir, &o);
        assert_eq!(names(&b), vec!["Amount", "ItemId"]);
        let want = reference(&dir, "Amount, ItemId", Some("EventDate = '2025-12-07'"));
        assert_eq!(rows(&b), rows(&want));
        assert_eq!(r.objects_skipped, 0);
    }

    #[test]
    fn test_s4_no_match_keeps_columns_and_bad_column_is_an_error() {
        let dir = fixture("s4");
        let o = PrefixScan { filter: Some("ItemId = 999999".into()), ..Default::default() };
        let (b, r) = scan(&dir, &o);
        assert_eq!(b.num_rows, 0);
        assert_eq!(names(&b), vec!["ItemId", "Amount", "EventDate"]);
        assert_eq!(r.objects_skipped, 5);
        let bad = PrefixScan { columns: Some(vec!["Nope".into()]), ..Default::default() };
        let e = scan_parquet_prefix(Arc::new(LocalStore::new(&dir)), "", &bad).unwrap_err();
        assert!(format!("{e}").contains("column Nope not in"), "{e}");
    }

    #[test]
    fn test_s6_cache_serves_unchanged_objects_and_refetches_changed_ones() {
        use kore_object_store::ObjectMeta;
        /// LocalStore plus a modified time per key (LocalStore lists none), settable by the test.
        struct Timed {
            inner: LocalStore,
            stamp: Mutex<std::collections::HashMap<String, u64>>,
        }
        impl ObjectStore for Timed {
            fn store_name(&self) -> &str {
                "timed"
            }
            fn put(&self, p: &str, d: &[u8]) -> Result<(), KoreError> {
                self.inner.put(p, d)
            }
            fn get(&self, p: &str) -> Result<Vec<u8>, KoreError> {
                self.inner.get(p)
            }
            fn get_range(&self, p: &str, s: u64, l: usize) -> Result<Vec<u8>, KoreError> {
                self.inner.get_range(p, s, l)
            }
            fn object_size(&self, p: &str) -> Result<u64, KoreError> {
                self.inner.object_size(p)
            }
            fn delete(&self, p: &str) -> Result<(), KoreError> {
                self.inner.delete(p)
            }
            fn list(&self, p: &str) -> Result<Vec<ObjectMeta>, KoreError> {
                let st = self.stamp.lock().unwrap();
                Ok(self
                    .inner
                    .list(p)?
                    .into_iter()
                    .map(|mut o| {
                        o.modified = Some(*st.get(&o.path).unwrap_or(&1));
                        o
                    })
                    .collect())
            }
        }
        let dir = fixture("s6");
        let cache = std::env::temp_dir().join(format!("kore_scan_s6_cache_{}", std::process::id()));
        std::fs::remove_dir_all(&cache).ok();
        let store = Arc::new(Timed { inner: LocalStore::new(&dir), stamp: Mutex::new(Default::default()) });
        let o = PrefixScan {
            filter: Some("ItemId IN (1005, 3150)".into()),
            cache_dir: Some(cache.clone()),
            ..Default::default()
        };
        let (a, r1) = scan_parquet_prefix(store.clone(), "", &o).unwrap();
        assert_eq!((r1.cache_hits, r1.cache_writes, r1.requests), (0, 5, 5), "{r1:?}");
        let (b, r2) = scan_parquet_prefix(store.clone(), "", &o).unwrap();
        assert_eq!((r2.cache_hits, r2.cache_writes, r2.requests, r2.bytes_fetched), (5, 0, 0, 0), "{r2:?}");
        assert_eq!(rows(&a), rows(&b));
        assert_eq!(rows(&a), rows(&reference(&dir, "*", Some("ItemId IN (1005, 3150)"))));

        // rewrite object 1 with other values and a newer modified time: only it is fetched again
        use arrow_array::{ArrayRef, Float64Array, Int64Array, RecordBatch, StringArray};
        let p = dir.join("part-00001.snappy.parquet");
        let cols: Vec<(&str, ArrayRef)> = vec![
            ("ItemId", Arc::new(Int64Array::from(vec![1005i64, 1006]))),
            ("Amount", Arc::new(Float64Array::from(vec![-1.0, -2.0]))),
            ("EventDate", Arc::new(StringArray::from(vec!["2026-01-01", "2026-01-02"]))),
        ];
        let rb = RecordBatch::try_from_iter(cols).unwrap();
        let mut w =
            parquet::arrow::ArrowWriter::try_new(std::fs::File::create(&p).unwrap(), rb.schema(), None).unwrap();
        w.write(&rb).unwrap();
        w.close().unwrap();
        let key = LocalStore::new(&dir)
            .list("")
            .unwrap()
            .into_iter()
            .find(|m| m.path.ends_with("part-00001.snappy.parquet"))
            .unwrap()
            .path;
        store.stamp.lock().unwrap().insert(key, 2);
        let (c, r3) = scan_parquet_prefix(store, "", &o).unwrap();
        assert_eq!((r3.cache_hits, r3.cache_writes, r3.requests), (4, 1, 1), "{r3:?}");
        assert_eq!(rows(&c), rows(&reference(&dir, "*", Some("ItemId IN (1005, 3150)"))));
        assert!(rows(&c).iter().any(|r| r.contains("2026-01-01")), "new data must be read");
        std::fs::remove_dir_all(&cache).ok();
    }

    #[test]
    fn test_s7_probe_skips_objects_on_integer_columns_and_equals_no_probe() {
        let dir = fixture("s7");
        for f in [
            "ItemId IN (1005, 3150) AND EventDate >= '2025-12-01'",
            "ItemId = 2042 AND Amount > 0",
            "ItemId > 4150 AND EventDate LIKE '2025-12-0%'",
            "EventDate = '2025-12-03'",
        ] {
            let on = PrefixScan { filter: Some(f.into()), prune: false, ..Default::default() };
            let off = PrefixScan { probe: false, ..on.clone() };
            let (a, ra) = scan(&dir, &on);
            let (b, rb) = scan(&dir, &off);
            let want = reference(&dir, "*", Some(f));
            assert_eq!(rows(&a), rows(&want), "probe on: {f}");
            assert_eq!(rows(&b), rows(&want), "probe off: {f}");
            assert_eq!(rb.objects_probe_skipped, 0, "{f}");
            if f.starts_with("ItemId IN") {
                assert_eq!(ra.objects_probe_skipped, 3, "{f}: {ra:?}");
            }
            if f.starts_with("EventDate") {
                assert_eq!(ra.objects_probe_skipped, 0, "text-only filter is not probed: {f}");
            }
        }
    }

    #[test]
    fn test_s8_several_prefixes_one_queue_with_hive_columns() {
        let src = fixture("s8src");
        let base = std::env::temp_dir().join("kore_scan_s8");
        std::fs::remove_dir_all(&base).ok();
        for (d, files) in [("LoadDate=2026-01-02", [0usize, 1]), ("LoadDate=2026-01-05", [3, 4])] {
            std::fs::create_dir_all(base.join(d)).unwrap();
            for k in files {
                let n = format!("part-{k:05}.snappy.parquet");
                std::fs::copy(src.join(&n), base.join(d).join(&n)).unwrap();
            }
        }
        let o = PrefixScan {
            filter: Some("ItemId IN (5, 1005, 3005, 4005)".into()),
            hive_partitions: true,
            ..Default::default()
        };
        let (b, r) = scan_parquet_prefixes(
            Arc::new(LocalStore::new(&base)),
            &["LoadDate=2026-01-02".into(), "LoadDate=2026-01-05".into()],
            &o,
        )
        .unwrap();
        assert_eq!((r.prefixes, r.objects, b.num_rows), (2, 4, 4), "{r:?}");
        assert_eq!(names(&b), vec!["ItemId", "Amount", "EventDate", "LoadDate"]);
        let got: Vec<(i64, String)> = (0..b.num_rows)
            .map(|i| {
                let ColumnData::Int64(ids) = &b.columns[0].data else { panic!() };
                let ColumnData::Str(d) = &b.columns[3].data else { panic!() };
                (ids[i].unwrap(), d[i].clone().unwrap())
            })
            .collect();
        assert_eq!(
            got,
            vec![
                (5, "2026-01-02".into()),
                (1005, "2026-01-02".into()),
                (3005, "2026-01-05".into()),
                (4005, "2026-01-05".into())
            ]
        );
        // without the flag the columns are the files' own
        let (c, _) = scan_parquet_prefixes(
            Arc::new(LocalStore::new(&base)),
            &["LoadDate=2026-01-02".into(), "LoadDate=2026-01-05".into()],
            &PrefixScan { hive_partitions: false, ..o },
        )
        .unwrap();
        assert_eq!(names(&c), vec!["ItemId", "Amount", "EventDate"]);
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn test_s5_one_request_per_small_object_and_footer_fallback() {
        let dir = fixture("s5");
        let (a, r) = scan(&dir, &PrefixScan::default());
        assert_eq!(a.num_rows, 1000);
        assert_eq!(r.requests, 5, "whole small object fits in the tail read");
        // a tail guess smaller than the footer needs a second request per object
        let (b, r2) = scan(&dir, &PrefixScan { tail_guess: 16, ..Default::default() });
        assert_eq!(rows(&a), rows(&b));
        assert!(r2.requests >= 10, "{r2:?}");
        assert_eq!(rows(&a), rows(&reference(&dir, "*", None)));
    }
    /// Many objects, each below the dictionary threshold: text and date columns with few distinct values come back
    /// as one dictionary column over the whole table (docs/TEXT_STORAGE.md), near-unique text as plain text, and
    /// every row has the same values as the objects read one by one.
    #[test]
    fn test_s9_small_objects_give_dictionary_columns() {
        use arrow_array::{ArrayRef, Date32Array, Int64Array, RecordBatch, StringArray};
        let dir = std::env::temp_dir().join("kore_scan_s9");
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        for k in 0..40i64 {
            let ids: Int64Array = (0..2000).map(|i| Some(k * 2000 + i)).collect();
            let day: Date32Array =
                (0..2000).map(|i| if i % 31 == 7 { None } else { Some(20_000 + ((k + i) % 28) as i32) }).collect();
            let code: StringArray = (0..2000).map(|i| Some(format!("C{}", (k * 3 + i) % 12))).collect();
            let tag: StringArray = (0..2000).map(|i| Some(format!("T{k}_{i}"))).collect();
            let cols: Vec<(&str, ArrayRef)> = vec![
                ("ItemId", Arc::new(ids)),
                ("EventDate", Arc::new(day)),
                ("Code", Arc::new(code)),
                ("Tag", Arc::new(tag)),
            ];
            let b = RecordBatch::try_from_iter(cols).unwrap();
            let f = std::fs::File::create(dir.join(format!("part-{k:05}.parquet"))).unwrap();
            let mut w = parquet::arrow::ArrowWriter::try_new(f, b.schema(), None).unwrap();
            w.write(&b).unwrap();
            w.close().unwrap();
        }
        let (b, _) = scan(&dir, &PrefixScan { threads: 4, ..Default::default() });
        assert_eq!(b.num_rows, 80_000);
        let col = |n: &str| &b.columns.iter().find(|c| c.name == n).unwrap().data;
        assert!(
            matches!(col("EventDate"), ColumnData::StrDict { dict, .. } if dict.len() == 28),
            "{:?}",
            col("EventDate").dtype()
        );
        assert!(matches!(col("Code"), ColumnData::StrDict { dict, .. } if dict.len() == 12));
        assert!(matches!(col("Tag"), ColumnData::Str(_)));
        let text = |b: &DataBlock| -> Vec<String> {
            let mut v: Vec<String> = (0..b.num_rows)
                .map(|r| {
                    b.columns
                        .iter()
                        .map(|c| match &c.data {
                            ColumnData::Int64(x) => format!("{:?}", x[r]),
                            other => format!("{:?}", other.get_str(r)),
                        })
                        .collect::<Vec<_>>()
                        .join("|")
                })
                .collect();
            v.sort();
            v
        };
        assert_eq!(text(&b), text(&reference(&dir, "*", None)));
    }

    /// The fixture's 5 objects laid out as `b=<k % 2>/y=<2024 + k>/part.parquet` (two directory levels).
    fn hive_fixture(tag: &str) -> std::path::PathBuf {
        let src = fixture(&format!("{tag}src"));
        let base = std::env::temp_dir().join(format!("kore_scan_{tag}"));
        std::fs::remove_dir_all(&base).ok();
        for k in 0..5usize {
            let d = base.join(format!("b={}", k % 2)).join(format!("y={}", 2024 + k));
            std::fs::create_dir_all(&d).unwrap();
            std::fs::copy(src.join(format!("part-{k:05}.snappy.parquet")), d.join("part.parquet")).unwrap();
        }
        base
    }

    /// Reference: every object read in full, the directory values added as text columns, then the filter.
    fn hive_reference(base: &std::path::Path, filter: &str) -> DataBlock {
        let mut parts = Vec::new();
        for k in 0..5usize {
            let p = base.join(format!("b={}", k % 2)).join(format!("y={}", 2024 + k)).join("part.parquet");
            let mut b = kore_parquet::ParquetReader::new(&p).read().unwrap();
            let n = b.num_rows;
            b.columns.push(Column { name: "b".into(), data: ColumnData::Str(vec![Some(format!("{}", k % 2)); n]) });
            b.columns.push(Column { name: "y".into(), data: ColumnData::Str(vec![Some(format!("{}", 2024 + k)); n]) });
            parts.push(b);
        }
        let mut ctx = KqlContext::new();
        ctx.register("t", DataBlock::concat(parts).unwrap());
        kore_sql::query(&format!("SELECT * FROM t WHERE {filter}"), &ctx).unwrap()
    }

    #[test]
    fn test_s10_nested_local_dirs_and_hive_pruning_equal_the_full_filter() {
        let base = hive_fixture("s10");
        let store = || -> Arc<dyn ObjectStore> { Arc::new(LocalStore::new(&base)) };
        // nested directories are listed (as an object-store prefix list is)
        let (all, r) =
            scan_parquet_prefix(store(), "", &PrefixScan { hive_partitions: true, ..Default::default() }).unwrap();
        assert_eq!((r.objects, all.num_rows), (5, 1000), "{r:?}");
        assert_eq!(names(&all), vec!["ItemId", "Amount", "EventDate", "b", "y"]);
        for (f, objs_read) in [
            ("b = 1", 2),
            ("b = 0 AND y = 2026 AND ItemId < 2100", 1),
            ("y IN (2024, 2028) AND Amount IS NULL", 2),
            ("y BETWEEN 2025 AND 2026 AND ItemId >= 1150", 2),
            ("b = 1 OR ItemId = 5", 5),
            ("CAST(y AS BIGINT) - 2024 = ItemId / 1000 AND b = 0", 3),
            ("b = 7", 0),
            ("y > '2026' AND b = 0", 1),
        ] {
            let o = PrefixScan { filter: Some(f.into()), hive_partitions: true, threads: 4, ..Default::default() };
            let (got, r) = scan_parquet_prefix(store(), "", &o).unwrap();
            let want = hive_reference(&base, f);
            assert_eq!(names(&got), names(&want), "{f}");
            assert_eq!(rows(&got), rows(&want), "{f}");
            assert!(r.objects - r.objects_skipped <= objs_read.max(1), "{f}: {r:?}");
            // the same rows with pruning switched off
            let (p, _) =
                scan_parquet_prefix(store(), "", &PrefixScan { prune: false, probe: false, ..o.clone() }).unwrap();
            assert_eq!(rows(&p), rows(&want), "{f} (no statistics pruning)");
        }
        // requested columns: the directory columns are still added after them
        let o = PrefixScan {
            filter: Some("b = 1 AND ItemId < 1003".into()),
            columns: Some(vec!["ItemId".into()]),
            hive_partitions: true,
            ..Default::default()
        };
        let (got, _) = scan_parquet_prefix(store(), "", &o).unwrap();
        assert_eq!(names(&got), vec!["ItemId", "b", "y"]);
        assert_eq!(got.num_rows, 3);
        std::fs::remove_dir_all(&base).ok();
    }
}
