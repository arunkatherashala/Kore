//! Scan every Parquet object under one prefix into a single table
//! (docs/PREFIX_SCAN.md).
//!
//! For each object, in parallel:
//! 1. one range request for the footer (the size comes from the listing, see
//!    [`LazyParquetTable::open_sized`]);
//! 2. row groups whose min/max / null-count statistics prove that no row can
//!    make the filter TRUE are skipped ([`crate::stats_prune`]); an object with
//!    no row group left is not read at all;
//! 3. only the needed columns of the kept row groups are fetched;
//! 4. the filter is applied exactly with the SQL engine, so the result equals
//!    `SELECT <columns> FROM <all objects> WHERE <filter>`.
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
}

impl Default for PrefixScan {
    fn default() -> Self {
        // measured on 1,387 Spark files on S3 (docs/PREFIX_SCAN.md): 128 threads, 16 KiB tail were fastest
        Self { columns: None, filter: None, threads: 128, prune: true, tail_guess: 16 * 1024,
               cache_dir: None, cache_max_object: 64 << 20 }
    }
}

/// Numbers of one scan.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PrefixScanReport {
    /// Parquet objects under the prefix (other keys, e.g. `_SUCCESS`, are ignored).
    pub objects: usize,
    pub objects_bytes: u64,
    /// Objects with no row group left after pruning (only their footer was read).
    pub objects_skipped: usize,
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
}

/// Counts requests and bytes on the way to the real store.
struct Counting {
    inner: Arc<dyn ObjectStore>,
    requests: AtomicUsize,
    bytes: AtomicUsize,
}

impl ObjectStore for Counting {
    fn store_name(&self) -> &str { self.inner.store_name() }
    fn put(&self, p: &str, d: &[u8]) -> Result<(), KoreError> { self.inner.put(p, d) }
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
    fn delete(&self, p: &str) -> Result<(), KoreError> { self.inner.delete(p) }
    fn list(&self, p: &str) -> Result<Vec<kore_object_store::ObjectMeta>, KoreError> { self.inner.list(p) }
}

/// FNV-1a 64 of `s`: a stable file name for an object key.
fn fnv64(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3))
}

/// Serves objects from a local copy when one exists for the listed (size, modified); otherwise fetches a
/// small object whole once, writes the copy (temp file + rename) and serves from it. Larger objects and
/// objects without a modified time go to the store as range reads.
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

    fn whole(&self, key: &str) -> Result<Option<Arc<Vec<u8>>>, KoreError> {
        let Some(path) = self.file(key) else { return Ok(None) };
        if let Some(b) = self.mem.lock().unwrap().get(key) { return Ok(Some(b.clone())); }
        let size = self.meta[key].0;
        let bytes = match std::fs::read(&path) {
            Ok(b) if b.len() as u64 == size => { self.hits.fetch_add(1, Ordering::Relaxed); b }
            _ => {
                let b = self.inner.get(key)?;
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
    fn store_name(&self) -> &str { self.inner.store_name() }
    fn put(&self, p: &str, d: &[u8]) -> Result<(), KoreError> { self.inner.put(p, d) }
    fn get(&self, p: &str) -> Result<Vec<u8>, KoreError> {
        match self.whole(p)? { Some(b) => Ok(b.to_vec()), None => self.inner.get(p) }
    }
    fn get_range(&self, p: &str, start: u64, len: usize) -> Result<Vec<u8>, KoreError> {
        match self.whole(p)? {
            Some(b) => {
                let s = start as usize;
                b.get(s..s + len).map(|x| x.to_vec())
                    .ok_or_else(|| KoreError::InvalidArgument(format!("range {s}+{len} past end of {p}")))
            }
            None => self.inner.get_range(p, start, len),
        }
    }
    fn object_size(&self, p: &str) -> Result<u64, KoreError> {
        match self.meta.get(p) { Some((s, _)) => Ok(*s), None => self.inner.object_size(p) }
    }
    fn delete(&self, p: &str) -> Result<(), KoreError> { self.inner.delete(p) }
    fn list(&self, p: &str) -> Result<Vec<kore_object_store::ObjectMeta>, KoreError> { self.inner.list(p) }
}

/// Drop the in-memory copy of an object once its scan is done.
fn forget(store: &Option<Arc<CacheStore>>, key: &str) {
    if let Some(c) = store { c.mem.lock().unwrap().remove(key); }
}

fn parse_filter(filter: &str) -> Result<Expr, KoreError> {
    let sql = format!("SELECT * FROM t WHERE {filter}");
    let q = kore_sql::parse_query(&sql)
        .map_err(|e| KoreError::InvalidArgument(format!("filter: {e}")))?;
    single_table_stmt(&q)
        .and_then(|s| s.where_clause.clone())
        .ok_or_else(|| KoreError::InvalidArgument(format!("filter must be a plain boolean expression without subqueries: {filter}")))
}

/// The output columns, in order, matched case-insensitively against `file_cols`.
fn resolve(names: &[String], file_cols: &[String], key: &str) -> Result<Vec<String>, KoreError> {
    names.iter().map(|n| {
        file_cols.iter().find(|c| c.eq_ignore_ascii_case(n)).cloned()
            .ok_or_else(|| KoreError::InvalidArgument(format!("column {n} not in {key}")))
    }).collect()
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
}

fn scan_one(
    store: &Arc<dyn ObjectStore>, key: &str, size: u64, opts: &PrefixScan,
    filter: Option<&(String, Expr, HashSet<String>)>, force_read: bool,
) -> Result<FileOut, KoreError> {
    let t = LazyParquetTable::open_sized(store.clone(), key, size, opts.tail_guess)?;
    let n = t.metadata().num_row_groups();
    let mut keep: Vec<usize> = match filter {
        Some((_, w, _)) if opts.prune => row_groups_may_match(&t, w),
        _ => (0..n).collect(),
    };
    if keep.is_empty() && force_read && n > 0 { keep.push(0); }
    if keep.is_empty() {
        return Ok(FileOut { block: None, row_groups: n, row_groups_read: 0, rows_read: 0 });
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
    let (block, _) = t.read(Some(&read_cols), if keep.len() == n { None } else { Some(&keep) })?;
    let rows_read = block.num_rows;
    let block = match filter {
        Some((text, _, _)) => {
            let mut ctx = KqlContext::new();
            ctx.register("t", block);
            let mut b = kore_sql::query(&format!("SELECT * FROM t WHERE {text}"), &ctx)
                .map_err(|e| KoreError::InvalidArgument(format!("filter on {key}: {e}")))?;
            // `SELECT * FROM t` labels columns `t.<name>`; give back the object's own names
            for c in &mut b.columns {
                if let Some(n) = c.name.strip_prefix("t.") { c.name = n.to_string(); }
            }
            b
        }
        None => block,
    };
    Ok(FileOut { block: Some(project(block, &out_cols)), row_groups: n, row_groups_read: keep.len(), rows_read })
}

/// Scan every `.parquet` object under `prefix` of `store`.
pub fn scan_parquet_prefix(
    store: Arc<dyn ObjectStore>, prefix: &str, opts: &PrefixScan,
) -> Result<(DataBlock, PrefixScanReport), KoreError> {
    let t0 = Instant::now();
    let listed: Vec<kore_object_store::ObjectMeta> = store.list(prefix)?.into_iter()
        .filter(|o| o.path.to_ascii_lowercase().ends_with(".parquet") && o.size_bytes > 0)
        .collect();
    let mut objs: Vec<(String, u64)> = listed.iter().map(|o| (o.path.clone(), o.size_bytes as u64)).collect();
    objs.sort();
    let list_ms = t0.elapsed().as_secs_f64() * 1e3;
    let mut rep = PrefixScanReport {
        objects: objs.len(),
        objects_bytes: objs.iter().map(|o| o.1).sum(),
        list_ms,
        ..Default::default()
    };
    if objs.is_empty() {
        return Err(KoreError::InvalidArgument(format!("no .parquet objects under {prefix}")));
    }

    let filter = match &opts.filter {
        Some(f) if !f.trim().is_empty() => Some((f.clone(), parse_filter(f)?, sql_words(f))),
        _ => None,
    };
    let counting = Arc::new(Counting { inner: store, requests: AtomicUsize::new(0), bytes: AtomicUsize::new(0) });
    let cache: Option<Arc<CacheStore>> = opts.cache_dir.as_ref().map(|dir| Arc::new(CacheStore {
        inner: counting.clone(),
        dir: dir.clone(),
        max: opts.cache_max_object,
        meta: listed.iter().filter_map(|o| o.modified.map(|m| (o.path.clone(), (o.size_bytes as u64, m)))).collect(),
        hits: AtomicUsize::new(0),
        writes: AtomicUsize::new(0),
        mem: Mutex::new(std::collections::HashMap::new()),
    }));
    let cstore: Arc<dyn ObjectStore> = match &cache { Some(c) => c.clone(), None => counting.clone() };

    let t1 = Instant::now();
    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<(usize, FileOut)>> = Mutex::new(Vec::with_capacity(objs.len()));
    let first_err: Mutex<Option<KoreError>> = Mutex::new(None);
    let threads = opts.threads.clamp(1, 256).min(objs.len());
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| loop {
                if first_err.lock().map(|e| e.is_some()).unwrap_or(true) { return; }
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= objs.len() { return; }
                let (key, size) = &objs[i];
                let r = scan_one(&cstore, key, *size, opts, filter.as_ref(), false);
                forget(&cache, key);
                match r {
                    Ok(o) => results.lock().unwrap().push((i, o)),
                    Err(e) => { first_err.lock().unwrap().get_or_insert(e); return; }
                }
            });
        }
    });
    if let Some(e) = first_err.into_inner().unwrap() { return Err(e); }
    let mut results = results.into_inner().unwrap();
    results.sort_by_key(|r| r.0);

    let mut blocks = Vec::new();
    for (_, o) in results {
        rep.row_groups += o.row_groups;
        rep.row_groups_read += o.row_groups_read;
        rep.rows_read += o.rows_read;
        match o.block {
            Some(b) => blocks.push(b),
            None => rep.objects_skipped += 1,
        }
    }
    if blocks.is_empty() {
        // every object was skipped: read one row group of the first object so the
        // empty result still has the right columns
        let o = scan_one(&cstore, &objs[0].0, objs[0].1, opts, filter.as_ref(), true)?;
        rep.rows_read += o.rows_read;
        blocks.push(o.block.ok_or_else(|| KoreError::InvalidArgument(format!("{} has no row groups", objs[0].0)))?);
    }
    let names: Vec<String> = blocks[0].columns.iter().map(|c| c.name.clone()).collect();
    let blocks = blocks.into_iter().enumerate().map(|(i, b)| {
        let have: Vec<String> = b.columns.iter().map(|c| c.name.clone()).collect();
        if have.len() != names.len() || !names.iter().all(|n| have.iter().any(|h| h.eq_ignore_ascii_case(n))) {
            return Err(KoreError::SchemaMismatch(format!(
                "object #{i} has columns {have:?}, the first object has {names:?}")));
        }
        Ok(project(b, &names))
    }).collect::<Result<Vec<_>, _>>()?;
    let block = DataBlock::concat(blocks)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use kore_core::ColumnData;
    use kore_object_store::LocalStore;

    /// 5 objects; object k holds AccountId k*1000 .. k*1000+199 in 2 row groups of
    /// 100 rows, so a list of ids touches known objects and row groups only.
    fn fixture(tag: &str) -> std::path::PathBuf {
        use arrow_array::{ArrayRef, Float64Array, Int64Array, RecordBatch, StringArray};
        let dir = std::env::temp_dir().join(format!("kore_scan_{tag}"));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        for k in 0..5i64 {
            let ids: Int64Array = (0..200).map(|i| Some(k * 1000 + i)).collect();
            let mv: Float64Array = (0..200).map(|i| if i % 9 == 4 { None } else { Some((k * 1000 + i) as f64 * 1.25) }).collect();
            let d: StringArray = (0..200).map(|i| Some(format!("2025-12-{:02}", 1 + i % 28))).collect();
            let cols: Vec<(&str, ArrayRef)> = vec![("AccountId", Arc::new(ids)), ("EndingMarketValue", Arc::new(mv)), ("ActivityDate", Arc::new(d))];
            let b = RecordBatch::try_from_iter(cols).unwrap();
            let props = parquet::file::properties::WriterProperties::builder().set_max_row_group_row_count(Some(100)).build();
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
        let mut files: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "parquet")).collect();
        files.sort();
        let all = DataBlock::concat(files.iter().map(|p| kore_parquet::ParquetReader::new(p).read().unwrap()).collect()).unwrap();
        let mut ctx = KqlContext::new();
        ctx.register("t", all);
        let w = filter.map(|f| format!(" WHERE {f}")).unwrap_or_default();
        kore_sql::query(&format!("SELECT {select} FROM t{w}"), &ctx).unwrap()
    }

    fn rows(b: &DataBlock) -> Vec<String> {
        let mut v: Vec<String> = (0..b.num_rows).map(|r| {
            b.select_rows(&[r]).columns.iter().map(|c| match &c.data {
                ColumnData::Float64(x) => format!("F{:?}", x[0].map(f64::to_bits)),
                other => format!("{other:?}"),
            }).collect::<Vec<_>>().join("|")
        }).collect();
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
        let f = "AccountId IN (1005, 3150)";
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
            "AccountId IN (5, 1999, 4100)",
            "AccountId BETWEEN 2150 AND 3050",
            "AccountId >= 4190 OR AccountId < 3",
            "ActivityDate = '2025-12-05' AND AccountId < 2000",
            "EndingMarketValue IS NULL AND AccountId > 3000",
            "AccountId % 97 = 1",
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
            columns: Some(vec!["endingmarketvalue".into(), "ACCOUNTID".into()]),
            filter: Some("ActivityDate = '2025-12-07'".into()),
            ..Default::default()
        };
        let (b, r) = scan(&dir, &o);
        assert_eq!(names(&b), vec!["EndingMarketValue", "AccountId"]);
        let want = reference(&dir, "EndingMarketValue, AccountId", Some("ActivityDate = '2025-12-07'"));
        assert_eq!(rows(&b), rows(&want));
        assert_eq!(r.objects_skipped, 0);
    }

    #[test]
    fn test_s4_no_match_keeps_columns_and_bad_column_is_an_error() {
        let dir = fixture("s4");
        let o = PrefixScan { filter: Some("AccountId = 999999".into()), ..Default::default() };
        let (b, r) = scan(&dir, &o);
        assert_eq!(b.num_rows, 0);
        assert_eq!(names(&b), vec!["AccountId", "EndingMarketValue", "ActivityDate"]);
        assert_eq!(r.objects_skipped, 5);
        let bad = PrefixScan { columns: Some(vec!["Nope".into()]), ..Default::default() };
        let e = scan_parquet_prefix(Arc::new(LocalStore::new(&dir)), "", &bad).unwrap_err();
        assert!(format!("{e}").contains("column Nope not in"), "{e}");
    }

    #[test]
    fn test_s6_cache_serves_unchanged_objects_and_refetches_changed_ones() {
        use kore_object_store::ObjectMeta;
        /// LocalStore plus a modified time per key (LocalStore lists none), settable by the test.
        struct Timed { inner: LocalStore, stamp: Mutex<std::collections::HashMap<String, u64>> }
        impl ObjectStore for Timed {
            fn store_name(&self) -> &str { "timed" }
            fn put(&self, p: &str, d: &[u8]) -> Result<(), KoreError> { self.inner.put(p, d) }
            fn get(&self, p: &str) -> Result<Vec<u8>, KoreError> { self.inner.get(p) }
            fn get_range(&self, p: &str, s: u64, l: usize) -> Result<Vec<u8>, KoreError> { self.inner.get_range(p, s, l) }
            fn object_size(&self, p: &str) -> Result<u64, KoreError> { self.inner.object_size(p) }
            fn delete(&self, p: &str) -> Result<(), KoreError> { self.inner.delete(p) }
            fn list(&self, p: &str) -> Result<Vec<ObjectMeta>, KoreError> {
                let st = self.stamp.lock().unwrap();
                Ok(self.inner.list(p)?.into_iter().map(|mut o| { o.modified = Some(*st.get(&o.path).unwrap_or(&1)); o }).collect())
            }
        }
        let dir = fixture("s6");
        let cache = std::env::temp_dir().join("kore_scan_s6_cache");
        std::fs::remove_dir_all(&cache).ok();
        let store = Arc::new(Timed { inner: LocalStore::new(&dir), stamp: Mutex::new(Default::default()) });
        let o = PrefixScan { filter: Some("AccountId IN (1005, 3150)".into()), cache_dir: Some(cache.clone()), ..Default::default() };
        let (a, r1) = scan_parquet_prefix(store.clone(), "", &o).unwrap();
        assert_eq!((r1.cache_hits, r1.cache_writes, r1.requests), (0, 5, 5), "{r1:?}");
        let (b, r2) = scan_parquet_prefix(store.clone(), "", &o).unwrap();
        assert_eq!((r2.cache_hits, r2.cache_writes, r2.requests, r2.bytes_fetched), (5, 0, 0, 0), "{r2:?}");
        assert_eq!(rows(&a), rows(&b));
        assert_eq!(rows(&a), rows(&reference(&dir, "*", Some("AccountId IN (1005, 3150)"))));

        // rewrite object 1 with other values and a newer modified time: only it is fetched again
        use arrow_array::{ArrayRef, Float64Array, Int64Array, RecordBatch, StringArray};
        let p = dir.join("part-00001.snappy.parquet");
        let cols: Vec<(&str, ArrayRef)> = vec![
            ("AccountId", Arc::new(Int64Array::from(vec![1005i64, 1006]))),
            ("EndingMarketValue", Arc::new(Float64Array::from(vec![-1.0, -2.0]))),
            ("ActivityDate", Arc::new(StringArray::from(vec!["2026-01-01", "2026-01-02"]))),
        ];
        let rb = RecordBatch::try_from_iter(cols).unwrap();
        let mut w = parquet::arrow::ArrowWriter::try_new(std::fs::File::create(&p).unwrap(), rb.schema(), None).unwrap();
        w.write(&rb).unwrap();
        w.close().unwrap();
        let key = LocalStore::new(&dir).list("").unwrap().into_iter().find(|m| m.path.ends_with("part-00001.snappy.parquet")).unwrap().path;
        store.stamp.lock().unwrap().insert(key, 2);
        let (c, r3) = scan_parquet_prefix(store, "", &o).unwrap();
        assert_eq!((r3.cache_hits, r3.cache_writes, r3.requests), (4, 1, 1), "{r3:?}");
        assert_eq!(rows(&c), rows(&reference(&dir, "*", Some("AccountId IN (1005, 3150)"))));
        assert!(rows(&c).iter().any(|r| r.contains("2026-01-01")), "new data must be read");
        std::fs::remove_dir_all(&cache).ok();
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
}
