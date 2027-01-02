//! Key-to-file index for many-object Parquet prefixes (docs/FILE_INDEX.md).
//!
//! Spark output spreads one key (e.g. an item id) over thousands of small objects with no layout to prune
//! by, so a lookup has to open every object. [`build_file_index`] reads only the integer key column of every
//! object once and records, for each key, the (object, row group) pairs that hold it. [`scan_with_file_index`]
//! then opens only those pairs for a list of keys.
//!
//! Correctness: the index is built from the decoded column, so it lists every pair that holds a key. With
//! `verify`, the prefixes are listed again: an object that is new, or whose size or modified time changed, is
//! scanned in full with the same filter, and an object that is gone is dropped. The rows returned therefore
//! equal `SELECT .. FROM <all objects> WHERE key IN (keys) [AND where]`.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::pushdown::LazyParquetTable;
use crate::scan::{list_prefixes, scan_objects, PrefixScan, PrefixScanReport, Work};
use kore_core::{Column, ColumnData, DataBlock, KoreError};
use kore_object_store::{ObjectMeta, ObjectStore};

/// Value of the `format` meta row of a saved index.
const FORMAT: &str = "kore-file-index/1";

#[derive(Debug, Clone, PartialEq)]
pub struct IndexedObject {
    pub path: String,
    pub size: u64,
    pub modified: Option<u64>,
}

/// Which (object, row group) pairs hold each value of an integer key column.
#[derive(Debug, Clone, PartialEq)]
pub struct FileIndex {
    /// Where the objects live (e.g. `s3://bucket` or a local directory); set by the caller, kept in the file.
    pub source: String,
    pub key_col: String,
    pub prefixes: Vec<String>,
    pub objects: Vec<IndexedObject>,
    /// (key, object index, row group), sorted.
    pub postings: Vec<(i64, u32, u32)>,
}

/// Numbers of one index build.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FileIndexReport {
    pub objects: usize,
    pub postings: usize,
    pub distinct_keys: usize,
    pub rows_read: usize,
    pub bytes_fetched: u64,
    pub requests: usize,
    /// Objects that failed in the main pass and were read again with fewer workers.
    pub retried: usize,
    pub list_ms: f64,
    pub build_ms: f64,
}

/// Counts requests and bytes on the way to the real store.
struct Counted {
    inner: Arc<dyn ObjectStore>,
    requests: AtomicUsize,
    bytes: AtomicUsize,
}

impl ObjectStore for Counted {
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
    fn get_range(&self, p: &str, s: u64, l: usize) -> Result<Vec<u8>, KoreError> {
        let v = self.inner.get_range(p, s, l)?;
        self.requests.fetch_add(1, Ordering::Relaxed);
        self.bytes.fetch_add(v.len(), Ordering::Relaxed);
        Ok(v)
    }
    fn object_size(&self, p: &str) -> Result<u64, KoreError> {
        self.inner.object_size(p)
    }
    fn delete(&self, p: &str) -> Result<(), KoreError> {
        self.inner.delete(p)
    }
    fn list(&self, p: &str) -> Result<Vec<ObjectMeta>, KoreError> {
        self.inner.list(p)
    }
}

/// Distinct keys of `key_col` per row group of one object.
fn object_keys(
    store: &Arc<dyn ObjectStore>,
    path: &str,
    size: u64,
    key_col: &str,
    tail_guess: u64,
) -> Result<(Vec<(i64, u32)>, usize, String), KoreError> {
    use arrow_schema::DataType as A;
    let mut t = LazyParquetTable::open_sized(store.clone(), path, size, tail_guess)?;
    let ci = t
        .columns()
        .iter()
        .position(|c| c.eq_ignore_ascii_case(key_col))
        .ok_or_else(|| KoreError::InvalidArgument(format!("{path}: no column {key_col}")))?;
    let name = t.columns()[ci].clone();
    if let Some(ty) = t.arrow_types().and_then(|v| v.get(ci)) {
        if !matches!(ty, A::Int8 | A::Int16 | A::Int32 | A::Int64 | A::UInt8 | A::UInt16 | A::UInt32) {
            return Err(KoreError::InvalidArgument(format!("{path}: key column {name} is {ty}, not an integer")));
        }
    }
    let cols = [name.clone()];
    t.prefetch(&cols, None)?;
    let mut out = Vec::new();
    let mut rows = 0usize;
    for rg in 0..t.metadata().num_row_groups() {
        let (b, _) = t.read(Some(&cols), Some(&[rg]))?;
        rows += b.num_rows;
        let ColumnData::Int64(v) = &b.columns[0].data else {
            return Err(KoreError::InvalidArgument(format!("{path}: key column did not decode as BIGINT")));
        };
        let mut ks: Vec<i64> = v.iter().flatten().copied().collect();
        ks.sort_unstable();
        ks.dedup();
        out.extend(ks.into_iter().map(|k| (k, rg as u32)));
    }
    Ok((out, rows, name))
}

/// Read `key_col` of every `.parquet` object under `prefixes` and index which objects / row groups hold each key.
pub fn build_file_index(
    store: Arc<dyn ObjectStore>,
    prefixes: &[String],
    key_col: &str,
    threads: usize,
    tail_guess: u64,
) -> Result<(FileIndex, FileIndexReport), KoreError> {
    let t0 = Instant::now();
    let listed = list_prefixes(&store, prefixes)?;
    let mut rep =
        FileIndexReport { objects: listed.len(), list_ms: t0.elapsed().as_secs_f64() * 1e3, ..Default::default() };
    let counted = Arc::new(Counted { inner: store, requests: AtomicUsize::new(0), bytes: AtomicUsize::new(0) });
    let cstore: Arc<dyn ObjectStore> = counted.clone();
    let t1 = Instant::now();
    let parts: Mutex<Vec<(u32, Vec<(i64, u32)>, usize, String)>> = Mutex::new(Vec::with_capacity(listed.len()));
    // a failed object is retried after the pass with fewer workers (S3 drops connections under heavy load);
    // a hard error (wrong column type) stops the build at once
    let failed: Mutex<Vec<usize>> = Mutex::new(Vec::new());
    let first_err: Mutex<Option<KoreError>> = Mutex::new(None);
    let run = |todo: &[usize], workers: usize, last: bool| {
        let next = AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..workers.clamp(1, 1024).min(todo.len().max(1)) {
                s.spawn(|| loop {
                    if first_err.lock().map(|e| e.is_some()).unwrap_or(true) {
                        return;
                    }
                    let j = next.fetch_add(1, Ordering::Relaxed);
                    if j >= todo.len() {
                        return;
                    }
                    let i = todo[j];
                    let o = &listed[i];
                    match object_keys(&cstore, &o.path, o.size_bytes as u64, key_col, tail_guess) {
                        Ok((ks, rows, name)) => parts.lock().unwrap().push((i as u32, ks, rows, name)),
                        Err(e)
                            if !last
                                && !format!("{e}").contains("not an integer")
                                && !format!("{e}").contains("no column") =>
                        {
                            failed.lock().unwrap().push(i);
                        }
                        Err(e) => {
                            first_err
                                .lock()
                                .unwrap()
                                .get_or_insert(KoreError::InvalidArgument(format!("{}: {e}", o.path)));
                            return;
                        }
                    }
                });
            }
        });
    };
    let all: Vec<usize> = (0..listed.len()).collect();
    run(&all, threads, false);
    for workers in [16usize, 4] {
        let todo = std::mem::take(&mut *failed.lock().unwrap());
        if todo.is_empty() || first_err.lock().unwrap().is_some() {
            break;
        }
        rep.retried += todo.len();
        std::thread::sleep(std::time::Duration::from_secs(2));
        run(&todo, workers, workers == 4);
    }
    if let Some(e) = first_err.into_inner().unwrap() {
        return Err(e);
    }
    let mut postings = Vec::new();
    let mut col_name: Option<String> = None;
    for (oi, ks, rows, name) in parts.into_inner().unwrap() {
        col_name.get_or_insert(name);
        rep.rows_read += rows;
        postings.extend(ks.into_iter().map(|(k, rg)| (k, oi, rg)));
    }
    postings.sort_unstable();
    rep.postings = postings.len();
    rep.distinct_keys = {
        let mut n = 0usize;
        let mut last = None;
        for p in &postings {
            if last != Some(p.0) {
                n += 1;
                last = Some(p.0);
            }
        }
        n
    };
    rep.requests = counted.requests.load(Ordering::Relaxed);
    rep.bytes_fetched = counted.bytes.load(Ordering::Relaxed) as u64;
    rep.build_ms = t1.elapsed().as_secs_f64() * 1e3;
    let objects = listed
        .into_iter()
        .map(|o| IndexedObject { path: o.path, size: o.size_bytes as u64, modified: o.modified })
        .collect();
    Ok((
        FileIndex {
            source: String::new(),
            key_col: col_name.unwrap_or_else(|| key_col.to_string()),
            prefixes: prefixes.to_vec(),
            objects,
            postings,
        },
        rep,
    ))
}

impl FileIndex {
    /// (object index, row groups) holding any of `keys`, object order.
    pub fn locate(&self, keys: &[i64]) -> BTreeMap<u32, Vec<usize>> {
        let mut out: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
        for &k in keys {
            let lo = self.postings.partition_point(|p| p.0 < k);
            for p in self.postings[lo..].iter().take_while(|p| p.0 == k) {
                let v = out.entry(p.1).or_default();
                if !v.contains(&(p.2 as usize)) {
                    v.push(p.2 as usize);
                }
            }
        }
        for v in out.values_mut() {
            v.sort_unstable();
        }
        out
    }

    /// Write the index as one `.kore` table (kore-store `KoreWriter`) with columns
    /// `key, obj, rg, text, size, modified`. Row kinds, in this order:
    /// - meta (`obj` NULL): `text` = `field=value` for `format`, `source`, `key_col` and one `prefix` per prefix;
    /// - object (`key` NULL, `obj` = its number): `text` = path, `size`, `modified`;
    /// - posting (`key` set): `key, obj, rg`, sorted (the writer delta/RLE-encodes them).
    ///
    /// Written to `<path>.tmp` and renamed, so a reader never sees half a file.
    pub fn save(&self, path: &Path) -> Result<(), KoreError> {
        let io = |e: std::io::Error| KoreError::InvalidArgument(format!("file index {}: {e}", path.display()));
        let mut meta =
            vec![format!("format={FORMAT}"), format!("source={}", self.source), format!("key_col={}", self.key_col)];
        meta.extend(self.prefixes.iter().map(|p| format!("prefix={p}")));
        let (m, o, p) = (meta.len(), self.objects.len(), self.postings.len());
        let n = m + o + p;
        let mut key = Vec::with_capacity(n);
        let mut obj = Vec::with_capacity(n);
        let mut rg = Vec::with_capacity(n);
        let mut text = Vec::with_capacity(n);
        let mut size = Vec::with_capacity(n);
        let mut modified = Vec::with_capacity(n);
        for t in meta {
            key.push(None);
            obj.push(None);
            rg.push(None);
            text.push(Some(t));
            size.push(None);
            modified.push(None);
        }
        for (i, x) in self.objects.iter().enumerate() {
            key.push(None);
            obj.push(Some(i as i64));
            rg.push(None);
            text.push(Some(x.path.clone()));
            size.push(Some(x.size as i64));
            modified.push(x.modified.map(|v| v as i64));
        }
        for &(k, ob, g) in &self.postings {
            key.push(Some(k));
            obj.push(Some(ob as i64));
            rg.push(Some(g as i64));
            text.push(None);
            size.push(None);
            modified.push(None);
        }
        let block = DataBlock::new(vec![
            Column::int64("key", key),
            Column::int64("obj", obj),
            Column::int64("rg", rg),
            Column::str_col("text", text),
            Column::int64("size", size),
            Column::int64("modified", modified),
        ])?;
        let tmp = path.with_extension("tmp");
        kore_store::KoreWriter::write_file(&tmp, &block).map_err(io)?;
        std::fs::rename(&tmp, path).map_err(io)
    }

    pub fn load(path: &Path) -> Result<Self, KoreError> {
        let bad = |m: String| KoreError::InvalidArgument(format!("file index {}: {m}", path.display()));
        let b = kore_store::KoreReader::read_file(path).map_err(|e| bad(e.to_string()))?;
        let col = |name: &str| {
            b.column(name).map(|c| &c.data).ok_or_else(|| bad(format!("not a KORE file index: no column {name}")))
        };
        let int = |name: &str| match col(name)? {
            ColumnData::Int64(v) => Ok(v),
            _ => Err(bad(format!("column {name} is not an integer column"))),
        };
        let (key, obj, rg, size, modified) = (int("key")?, int("obj")?, int("rg")?, int("size")?, int("modified")?);
        let text = col("text")?;
        let mut ix = FileIndex {
            source: String::new(),
            key_col: String::new(),
            prefixes: vec![],
            objects: vec![],
            postings: vec![],
        };
        let mut format = None;
        for r in 0..b.num_rows {
            match (key[r], obj[r]) {
                (None, None) => {
                    let t = text.get_str(r).ok_or_else(|| bad(format!("meta row {r} has no text")))?;
                    match t.split_once('=') {
                        Some(("format", v)) => format = Some(v.to_string()),
                        Some(("source", v)) => ix.source = v.into(),
                        Some(("key_col", v)) => ix.key_col = v.into(),
                        Some(("prefix", v)) => ix.prefixes.push(v.into()),
                        _ => return Err(bad(format!("unknown meta row {t:?}"))),
                    }
                }
                (None, Some(o)) => {
                    if o as usize != ix.objects.len() {
                        return Err(bad(format!("object row {r} has number {o}, expected {}", ix.objects.len())));
                    }
                    let path = text.get_str(r).ok_or_else(|| bad(format!("object {o} has no path")))?.to_string();
                    ix.objects.push(IndexedObject {
                        path,
                        size: size[r].unwrap_or(0) as u64,
                        modified: modified[r].map(|v| v as u64),
                    });
                }
                (Some(k), Some(o)) => {
                    if o < 0 || o as usize >= ix.objects.len() {
                        return Err(bad(format!("posting row {r} points at object {o} of {}", ix.objects.len())));
                    }
                    let g = rg[r].ok_or_else(|| bad(format!("posting row {r} has no row group")))?;
                    ix.postings.push((k, o as u32, g as u32));
                }
                (Some(_), None) => return Err(bad(format!("row {r} has a key but no object"))),
            }
        }
        if format.as_deref() != Some(FORMAT) {
            return Err(bad(format!("not a KORE file index (format {format:?}, expected {FORMAT})")));
        }
        if !ix.postings.windows(2).all(|w| w[0] <= w[1]) {
            return Err(bad("postings are not sorted".into()));
        }
        Ok(ix)
    }
}

/// Numbers of one indexed scan.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct IndexedScanReport {
    pub scan: PrefixScanReport,
    /// Objects the index pointed at / new or changed since the index (scanned in full) / gone.
    pub objects_from_index: usize,
    pub objects_changed: usize,
    pub objects_gone: usize,
    pub verified: bool,
}

/// Rows with `key_col IN (keys)` (and `opts.filter`, if any) from the objects the index points at. With `verify`,
/// objects that are new or changed since the index was built are scanned too, so the result is exact.
pub fn scan_with_file_index(
    store: Arc<dyn ObjectStore>,
    idx: &FileIndex,
    keys: &[i64],
    opts: &PrefixScan,
    verify: bool,
) -> Result<(DataBlock, IndexedScanReport), KoreError> {
    let t0 = Instant::now();
    let mut out = IndexedScanReport { verified: verify, ..Default::default() };
    let hits = idx.locate(keys);
    let mut work: Vec<Work> = Vec::new();
    let mut listed: Vec<ObjectMeta> = Vec::new();
    if verify {
        listed = list_prefixes(&store, &idx.prefixes)?;
        let now: HashMap<&str, &ObjectMeta> = listed.iter().map(|o| (o.path.as_str(), o)).collect();
        let known: HashMap<&str, usize> = idx.objects.iter().enumerate().map(|(i, o)| (o.path.as_str(), i)).collect();
        for o in &listed {
            match known.get(o.path.as_str()) {
                Some(&i) => {
                    let io = &idx.objects[i];
                    if io.size == o.size_bytes as u64 && io.modified == o.modified {
                        if let Some(rgs) = hits.get(&(i as u32)) {
                            work.push((o.path.clone(), io.size, Some(rgs.clone())));
                            out.objects_from_index += 1;
                        }
                    } else {
                        work.push((o.path.clone(), o.size_bytes as u64, None));
                        out.objects_changed += 1;
                    }
                }
                None => {
                    work.push((o.path.clone(), o.size_bytes as u64, None));
                    out.objects_changed += 1;
                }
            }
        }
        out.objects_gone = idx.objects.iter().filter(|o| !now.contains_key(o.path.as_str())).count();
    } else {
        for (&i, rgs) in &hits {
            let o = &idx.objects[i as usize];
            work.push((o.path.clone(), o.size, Some(rgs.clone())));
            listed.push(ObjectMeta { path: o.path.clone(), size_bytes: o.size as usize, modified: o.modified });
        }
        out.objects_from_index = work.len();
    }
    let in_list = if keys.is_empty() {
        "NULL".to_string()
    } else {
        keys.iter().map(|k| k.to_string()).collect::<Vec<_>>().join(", ")
    };
    let key_pred = format!("{} IN ({in_list})", idx.key_col);
    let filter = match &opts.filter {
        Some(f) if !f.trim().is_empty() => format!("({key_pred}) AND ({f})"),
        _ => key_pred,
    };
    let o2 = PrefixScan { filter: Some(filter), ..opts.clone() };
    let rep = PrefixScanReport {
        prefixes: idx.prefixes.len(),
        list_ms: t0.elapsed().as_secs_f64() * 1e3,
        ..Default::default()
    };
    if work.is_empty() {
        // no object holds a key: read one object's first row group so the empty result has the right columns
        let o = idx.objects.first().ok_or_else(|| KoreError::InvalidArgument("file index has no objects".into()))?;
        work.push((o.path.clone(), o.size, Some(vec![0])));
        if listed.is_empty() {
            listed.push(ObjectMeta { path: o.path.clone(), size_bytes: o.size as usize, modified: o.modified });
        }
    }
    let (block, scan) = scan_objects(store, &listed, work, &o2, rep)?;
    out.scan = scan;
    Ok((block, out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kore_object_store::LocalStore;

    /// 6 objects in 2 prefixes; object k holds ids (k*7 + i) % 50 for i in 0..300, 3 row groups of 100 rows,
    /// so every id sits in several objects and row groups.
    fn fixture(tag: &str) -> std::path::PathBuf {
        use arrow_array::{ArrayRef, Float64Array, Int32Array, RecordBatch, StringArray};
        let base = std::env::temp_dir().join(format!("kore_fidx_{tag}"));
        std::fs::remove_dir_all(&base).ok();
        for k in 0..6i32 {
            let d = base.join(if k < 3 { "LoadDate=2026-01-02" } else { "LoadDate=2026-01-05" });
            std::fs::create_dir_all(&d).unwrap();
            let ids: Int32Array = (0..300)
                .map(|i| if i % 37 == 5 { None } else { Some((k * 7 + i) % 50 + if k == 5 { 1000 } else { 0 }) })
                .collect();
            let q: Float64Array = (0..300).map(|i| Some((k * 1000 + i) as f64 / 4.0)).collect();
            let t: StringArray = (0..300).map(|i| Some(format!("T{k}_{i}"))).collect();
            let cols: Vec<(&str, ArrayRef)> =
                vec![("ItemId", Arc::new(ids)), ("Quantity", Arc::new(q)), ("Tag", Arc::new(t))];
            let b = RecordBatch::try_from_iter(cols).unwrap();
            let props =
                parquet::file::properties::WriterProperties::builder().set_max_row_group_row_count(Some(100)).build();
            let f = std::fs::File::create(d.join(format!("part-{k:05}.parquet"))).unwrap();
            let mut w = parquet::arrow::ArrowWriter::try_new(f, b.schema(), Some(props)).unwrap();
            w.write(&b).unwrap();
            w.close().unwrap();
        }
        base
    }

    fn prefixes() -> Vec<String> {
        vec!["LoadDate=2026-01-02".into(), "LoadDate=2026-01-05".into()]
    }

    fn rows(b: &DataBlock) -> Vec<String> {
        let mut v: Vec<String> = (0..b.num_rows)
            .map(|r| b.select_rows(&[r]).columns.iter().map(|c| format!("{:?}", c.data)).collect::<Vec<_>>().join("|"))
            .collect();
        v.sort();
        v
    }

    fn full(base: &Path, filter: &str) -> DataBlock {
        let o = PrefixScan { filter: Some(filter.into()), ..Default::default() };
        crate::scan::scan_parquet_prefixes(Arc::new(LocalStore::new(base)), &prefixes(), &o).unwrap().0
    }

    #[test]
    fn test_f1_index_scan_equals_full_scan_and_reads_fewer_objects() {
        let base = fixture("f1");
        let st: Arc<dyn ObjectStore> = Arc::new(LocalStore::new(&base));
        let (idx, br) = build_file_index(st.clone(), &prefixes(), "itemid", 8, 16 * 1024).unwrap();
        assert_eq!((br.objects, idx.objects.len()), (6, 6));
        let file = base.join("items.kore");
        idx.save(&file).unwrap();
        let idx2 = FileIndex::load(&file).unwrap();
        assert_eq!(idx, idx2);
        for (keys, extra) in [
            (vec![3i64], None),
            (vec![1003, 7, 49, 77777], None),
            (vec![12, 13], Some("Quantity > 1000")),
            (vec![], None),
        ] {
            let in_list = if keys.is_empty() {
                "NULL".into()
            } else {
                keys.iter().map(|k| k.to_string()).collect::<Vec<_>>().join(", ")
            };
            let f = match extra {
                Some(e) => format!("ItemId IN ({in_list}) AND {e}"),
                None => format!("ItemId IN ({in_list})"),
            };
            let want = full(&base, &f);
            for verify in [false, true] {
                let o = PrefixScan { filter: extra.map(String::from), ..Default::default() };
                let (got, r) = scan_with_file_index(st.clone(), &idx2, &keys, &o, verify).unwrap();
                assert_eq!(rows(&got), rows(&want), "{f} verify={verify}");
                assert_eq!(r.objects_changed, 0);
            }
        }
        // id 1003 only lives in object 5: one object opened
        let (_, r) = scan_with_file_index(st.clone(), &idx2, &[1003], &PrefixScan::default(), false).unwrap();
        assert_eq!((r.objects_from_index, r.scan.objects), (1, 1), "{r:?}");
    }

    #[test]
    fn test_f2_verify_scans_new_and_changed_objects() {
        let base = fixture("f2");
        /// LocalStore with a settable modified time per key (LocalStore lists none).
        struct Timed {
            inner: LocalStore,
            stamp: Mutex<HashMap<String, u64>>,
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
        let timed = Arc::new(Timed { inner: LocalStore::new(&base), stamp: Mutex::new(HashMap::new()) });
        let st: Arc<dyn ObjectStore> = timed.clone();
        let (idx, _) = build_file_index(st.clone(), &prefixes(), "ItemId", 4, 16 * 1024).unwrap();
        // a new object holding id 3, written after the index
        {
            use arrow_array::{ArrayRef, Float64Array, Int32Array, RecordBatch, StringArray};
            let cols: Vec<(&str, ArrayRef)> = vec![
                ("ItemId", Arc::new(Int32Array::from(vec![3, 4]))),
                ("Quantity", Arc::new(Float64Array::from(vec![9.5, 1.0]))),
                ("Tag", Arc::new(StringArray::from(vec!["NEW_1", "NEW_2"]))),
            ];
            let b = RecordBatch::try_from_iter(cols).unwrap();
            let f = std::fs::File::create(base.join("LoadDate=2026-01-05").join("part-99999.parquet")).unwrap();
            let mut w = parquet::arrow::ArrowWriter::try_new(f, b.schema(), None).unwrap();
            w.write(&b).unwrap();
            w.close().unwrap();
        }
        let want = full(&base, "ItemId IN (3)");
        let (got, r) = scan_with_file_index(st.clone(), &idx, &[3], &PrefixScan::default(), true).unwrap();
        assert_eq!(rows(&got), rows(&want));
        assert!(rows(&got).iter().any(|x| x.contains("NEW_1")));
        assert_eq!(r.objects_changed, 1, "{r:?}");
        // without verify the new object is not seen (documented)
        let (stale, _) = scan_with_file_index(st.clone(), &idx, &[3], &PrefixScan::default(), false).unwrap();
        assert!(!rows(&stale).iter().any(|x| x.contains("NEW_1")));
        // an indexed object whose modified time changed is scanned in full
        let k = idx.objects[0].path.clone();
        timed.stamp.lock().unwrap().insert(k, 2);
        let (_, r2) = scan_with_file_index(st, &idx, &[3], &PrefixScan::default(), true).unwrap();
        assert_eq!(r2.objects_changed, 2, "{r2:?}");
    }

    #[test]
    fn test_f3_non_integer_key_is_an_error_and_bad_file_is_rejected() {
        let base = fixture("f3");
        let st: Arc<dyn ObjectStore> = Arc::new(LocalStore::new(&base));
        let e = build_file_index(st, &prefixes(), "Tag", 4, 16 * 1024).unwrap_err();
        assert!(format!("{e}").contains("not an integer"), "{e}");
        let bad = base.join("bad.kore");
        std::fs::write(&bad, b"nope").unwrap();
        assert!(FileIndex::load(&bad).is_err());
        // a valid .kore table that is not an index
        let other =
            DataBlock::new(vec![Column::int64("key", vec![Some(1)]), Column::int64("obj", vec![None])]).unwrap();
        kore_store::KoreWriter::write_file(&bad, &other).unwrap();
        let e = FileIndex::load(&bad).unwrap_err();
        assert!(format!("{e}").contains("not a KORE file index"), "{e}");
        // the saved index is a plain .kore table
        let st: Arc<dyn ObjectStore> = Arc::new(LocalStore::new(&base));
        let (idx, _) = build_file_index(st, &prefixes(), "ItemId", 4, 16 * 1024).unwrap();
        let f = base.join("items.kore");
        idx.save(&f).unwrap();
        let t = kore_store::KoreReader::read_file(&f).unwrap();
        assert_eq!(t.num_rows, 3 + idx.prefixes.len() + idx.objects.len() + idx.postings.len());
    }
}
