//! Projection pushdown (and simple row-group skipping) for SQL over Parquet
//! tables held in an object store.
//!
//! A table registered with [`PushdownContext::register_parquet`] is lazy: only
//! the Parquet footer is fetched at register time. When a query runs, the set
//! of columns the query references is worked out from the SQL, and only those
//! column chunks are fetched through [`kore_parquet::read_ranged`]. The SQL
//! itself runs unchanged on the narrower table.
//!
//! Correctness rules (see docs/PUSHDOWN.md):
//! * The column set is a superset: every column whose name appears anywhere in
//!   the SQL text as a word or a quoted name (case-insensitive) is kept.
//! * When the set cannot be known (not SELECT/WITH, parse error, `*` or `t.*`
//!   outside `COUNT(*)`, NATURAL JOIN, PIVOT/UNPIVOT, positional column
//!   aliases on a table, a view named in the query), every lazy table is
//!   loaded in full.
//! * If the pushed-down run fails, the query is re-run over full loads and
//!   that result or error is returned, so error messages never change.
//! * Row groups are skipped only for a single-table query without subqueries,
//!   CTEs, joins or set operations, and only when the min/max and null-count
//!   statistics prove that no row of the group can make the WHERE clause TRUE
//!   (see [`crate::stats_prune`] and docs/ZONE_MAPS.md: `= < <= > >=`,
//!   BETWEEN, IN lists, IS [NOT] NULL, AND, OR of prunable branches, on
//!   integer, float, text, date, timestamp and boolean columns).
//!   If every group would be skipped, the smallest one is still read so the
//!   engine sees a table of the same shape.

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};

use crate::stats_prune::{may_match, prefix_instants, ColStats, Domain, Inst};
use kore_core::{DataBlock, KoreError};
use kore_object_store::ObjectStore;
use kore_sql::ast::*;
use kore_sql::KqlContext;
use parquet::file::metadata::{ParquetMetaData, ParquetMetaDataReader};

/// A Parquet object whose footer is cached; columns are fetched per query.
pub struct LazyParquetTable {
    store: Arc<dyn ObjectStore>,
    key: String,
    file_len: u64,
    /// Last 8 bytes of the object (footer length + "PAR1").
    tail: Vec<u8>,
    /// Footer metadata bytes, at `file_len - 8 - meta.len()`.
    meta_bytes: Vec<u8>,
    meta: Arc<ParquetMetaData>,
    /// Top-level column names, file order.
    columns: Vec<String>,
    /// Arrow type each top-level column decodes to (as the reader sees it,
    /// embedded Arrow schema included); `None` if it could not be derived.
    arrow_types: Option<Vec<arrow_schema::DataType>>,
    /// Byte ranges of the object already fetched, `(start, bytes)`: the tail read of
    /// [`LazyParquetTable::open_sized`] and the spans of [`LazyParquetTable::prefetch`].
    cache: Vec<(u64, Vec<u8>)>,
    /// OffsetIndex of column chunks loaded by [`LazyParquetTable::load_page_index`], (row group, leaf) -> pages.
    /// When it holds every read chunk, [`LazyParquetTable::read_rows`] with a row list fetches only the pages
    /// holding those rows (docs/PAGE_INDEX.md).
    pub(crate) offsets: kore_parquet::PageOffsets,
    /// ColumnIndex of column chunks, (row group, leaf) -> per-page null flags, min / max, null counts.
    pub(crate) col_pages: std::collections::HashMap<(usize, usize), kore_parquet::ColumnPages>,
    /// Bloom filters fetched so far, (row group, leaf) -> filter (`None` = none or unreadable).
    pub(crate) blooms: std::collections::HashMap<(usize, usize), Option<parquet::bloom_filter::Sbbf>>,
    /// Byte ranges fetched by page-wise reads, kept so a later read of the same pages (the probe's columns, then
    /// all columns) does not fetch them again.
    pages_held: Mutex<Vec<(u64, Vec<u8>)>>,
}

impl LazyParquetTable {
    /// Fetch the footer of `key` (2 range requests) and keep it.
    pub fn open(store: Arc<dyn ObjectStore>, key: &str) -> Result<Self, KoreError> {
        let err = |m: String| KoreError::InvalidArgument(format!("parquet footer {key}: {m}"));
        let file_len = store.object_size(key)?;
        if file_len < 12 {
            return Err(err("object too small to be Parquet".into()));
        }
        let tail = store.get_range(key, file_len - 8, 8)?;
        if tail.len() != 8 || &tail[4..8] != b"PAR1" {
            return Err(err("missing PAR1 footer magic".into()));
        }
        let meta_len = u32::from_le_bytes([tail[0], tail[1], tail[2], tail[3]]) as u64;
        if meta_len + 8 > file_len {
            return Err(err("footer length exceeds object size".into()));
        }
        let meta_bytes = store.get_range(key, file_len - 8 - meta_len, meta_len as usize)?;
        Self::from_footer(store, key, file_len, tail, meta_bytes, Vec::new())
    }

    /// Open when the object size is already known (e.g. from a listing): one
    /// range request for the last `min(file_len, tail_guess)` bytes, which holds
    /// the footer of most files (one more request when it does not). The bytes
    /// are kept, so column chunks inside them are not fetched again; a small
    /// file is then read with a single request in total.
    pub fn open_sized(
        store: Arc<dyn ObjectStore>,
        key: &str,
        file_len: u64,
        tail_guess: u64,
    ) -> Result<Self, KoreError> {
        let err = |m: String| KoreError::InvalidArgument(format!("parquet footer {key}: {m}"));
        if file_len < 12 {
            return Err(err("object too small to be Parquet".into()));
        }
        let guess = file_len.min(tail_guess.max(8));
        let buf = store.get_range(key, file_len - guess, guess as usize)?;
        let n = buf.len();
        let tail = buf[n - 8..].to_vec();
        if &tail[4..8] != b"PAR1" {
            return Err(err("missing PAR1 footer magic".into()));
        }
        let meta_len = u32::from_le_bytes([tail[0], tail[1], tail[2], tail[3]]) as u64;
        if meta_len + 8 > file_len {
            return Err(err("footer length exceeds object size".into()));
        }
        let meta_bytes = if meta_len + 8 <= guess {
            buf[n - 8 - meta_len as usize..n - 8].to_vec()
        } else {
            store.get_range(key, file_len - 8 - meta_len, meta_len as usize)?
        };
        Self::from_footer(store, key, file_len, tail, meta_bytes, vec![(file_len - guess, buf)])
    }

    fn from_footer(
        store: Arc<dyn ObjectStore>,
        key: &str,
        file_len: u64,
        tail: Vec<u8>,
        meta_bytes: Vec<u8>,
        cache: Vec<(u64, Vec<u8>)>,
    ) -> Result<Self, KoreError> {
        let err = |m: String| KoreError::InvalidArgument(format!("parquet footer {key}: {m}"));
        let meta = ParquetMetaDataReader::decode_metadata(&meta_bytes).map_err(|e| err(e.to_string()))?;
        let columns = meta
            .file_metadata()
            .schema_descr()
            .root_schema()
            .get_fields()
            .iter()
            .map(|f| f.name().to_string())
            .collect::<Vec<String>>();
        let meta = Arc::new(meta);
        use parquet::arrow::arrow_reader::{ArrowReaderMetadata, ArrowReaderOptions};
        let arrow_types = ArrowReaderMetadata::try_new(meta.clone(), ArrowReaderOptions::new())
            .ok()
            .map(|m| m.schema().fields().iter().map(|f| f.data_type().clone()).collect::<Vec<_>>())
            .filter(|v| v.len() == columns.len());
        Ok(Self {
            store,
            key: key.to_string(),
            file_len,
            tail,
            meta_bytes,
            meta,
            columns,
            arrow_types,
            cache,
            offsets: Default::default(),
            col_pages: Default::default(),
            blooms: Default::default(),
            pages_held: Mutex::new(Vec::new()),
        })
    }

    /// Top-level column names in file order.
    pub fn columns(&self) -> &[String] {
        &self.columns
    }

    /// The field id of each top-level column (Parquet `field_id`, as Iceberg writes it), file order.
    pub fn field_ids(&self) -> Vec<Option<i32>> {
        self.meta
            .file_metadata()
            .schema_descr()
            .root_schema()
            .get_fields()
            .iter()
            .map(|f| {
                let b = f.get_basic_info();
                b.has_id().then(|| b.id())
            })
            .collect()
    }

    /// Rows in each row group, in order.
    pub fn row_group_rows(&self) -> Vec<u64> {
        self.meta.row_groups().iter().map(|g| g.num_rows().max(0) as u64).collect()
    }

    /// Bytes of the cached footer (tail + metadata).
    pub fn footer_len(&self) -> u64 {
        (self.tail.len() + self.meta_bytes.len()) as u64
    }

    pub fn metadata(&self) -> &ParquetMetaData {
        &self.meta
    }

    /// Arrow type each top-level column decodes to, in file order (`None` if it could not be derived).
    pub fn arrow_types(&self) -> Option<&[arrow_schema::DataType]> {
        self.arrow_types.as_deref()
    }

    /// Read `columns` (`None` = all) of `row_groups` (`None` = all). The footer
    /// is served from the cache, so the store sees only column-chunk ranges.
    /// Returns the block and the bytes fetched from the store.
    pub fn read(
        &self,
        columns: Option<&[String]>,
        row_groups: Option<&[usize]>,
    ) -> Result<(DataBlock, u64), KoreError> {
        self.read_rows(columns, row_groups, None)
    }

    /// [`read`](Self::read) decoding only `rows` (ascending, counted over the chosen row groups in order).
    pub fn read_rows(
        &self,
        columns: Option<&[String]>,
        row_groups: Option<&[usize]>,
        rows: Option<&[usize]>,
    ) -> Result<(DataBlock, u64), KoreError> {
        let meta_start = self.file_len - self.footer_len();
        let mut fetched = 0u64;
        let names: Option<Vec<&str>> = columns.map(|c| c.iter().map(|s| s.as_str()).collect());
        let page_mode = !self.offsets.is_empty() && rows.is_some();
        let in_held = |s: u64, e: u64| {
            self.pages_held
                .lock()
                .map(|h| h.iter().any(|(cs, b)| s >= *cs && e <= cs + b.len() as u64))
                .unwrap_or(false)
        };
        let paged = page_mode.then_some(kore_parquet::PagedRead {
            offsets: &self.offsets,
            gap: crate::pageindex::PAGE_GAP,
            held: Some(&in_held),
        });
        let (block, _st) = kore_parquet::read_ranged_rows_paged(
            self.file_len,
            |start, len| {
                if start == self.file_len - 8 && len == 8 {
                    return Ok(self.tail.clone());
                }
                if start == meta_start && len == self.meta_bytes.len() {
                    return Ok(self.meta_bytes.clone());
                }
                if let Some((cs, b)) =
                    self.cache.iter().find(|(cs, b)| start >= *cs && start + len as u64 <= cs + b.len() as u64)
                {
                    let s = (start - cs) as usize;
                    return Ok(b[s..s + len].to_vec());
                }
                if page_mode {
                    if let Ok(h) = self.pages_held.lock() {
                        if let Some((cs, b)) =
                            h.iter().find(|(cs, b)| start >= *cs && start + len as u64 <= cs + b.len() as u64)
                        {
                            let s = (start - cs) as usize;
                            return Ok(b[s..s + len].to_vec());
                        }
                    }
                }
                fetched += len as u64;
                let b = self.store.get_range(&self.key, start, len).map_err(|e| e.to_string())?;
                if page_mode {
                    if let Ok(mut h) = self.pages_held.lock() {
                        h.push((start, b.clone()));
                    }
                }
                Ok(b)
            },
            names.as_deref(),
            row_groups,
            rows,
            paged,
        )
        .map_err(|e| KoreError::InvalidArgument(format!("parquet range read {}: {e}", self.key)))?;
        Ok((block, fetched))
    }

    /// `len` bytes at `start`: from the bytes already held (footer tail, prefetched spans), else one range request.
    pub(crate) fn fetch_range(&self, start: u64, len: usize) -> Result<Vec<u8>, KoreError> {
        if let Some((cs, b)) =
            self.cache.iter().find(|(cs, b)| start >= *cs && start + len as u64 <= cs + b.len() as u64)
        {
            let s = (start - cs) as usize;
            return Ok(b[s..s + len].to_vec());
        }
        self.store.get_range(&self.key, start, len)
    }

    /// Load the OffsetIndex of `oi_leaves` and the ColumnIndex of `ci_leaves` in `row_groups` (entries already
    /// loaded are not fetched again; entries closer than [`crate::pageindex::PAGE_GAP`] are fetched in one request).
    /// `false` when some OffsetIndex is absent or unreadable (then no OffsetIndex is kept and reads take whole
    /// chunks). A missing or unreadable ColumnIndex only leaves that chunk without page statistics.
    pub(crate) fn load_page_index(
        &mut self,
        row_groups: &[usize],
        ci_leaves: &[usize],
        oi_leaves: &[usize],
    ) -> Result<bool, KoreError> {
        // (start, end, is offset index, row group, leaf)
        let mut want: Vec<(u64, u64, bool, usize, usize)> = Vec::new();
        for &rg in row_groups {
            let m = self.meta.row_group(rg);
            for &leaf in oi_leaves {
                if self.offsets.contains_key(&(rg, leaf)) {
                    continue;
                }
                let c = m.column(leaf);
                match (c.offset_index_offset(), c.offset_index_length()) {
                    (Some(o), Some(l)) if o >= 0 && l > 0 && (o as u64) + (l as u64) <= self.file_len => {
                        want.push((o as u64, o as u64 + l as u64, true, rg, leaf))
                    }
                    _ => {
                        self.offsets.clear();
                        return Ok(false);
                    }
                }
            }
            for &leaf in ci_leaves {
                if self.col_pages.contains_key(&(rg, leaf)) {
                    continue;
                }
                let c = m.column(leaf);
                if let (Some(o), Some(l)) = (c.column_index_offset(), c.column_index_length()) {
                    if o >= 0 && l > 0 && (o as u64) + (l as u64) <= self.file_len {
                        want.push((o as u64, o as u64 + l as u64, false, rg, leaf));
                    }
                }
            }
        }
        want.sort_unstable_by_key(|w| (w.0, w.1));
        let mut spans: Vec<(u64, u64)> = Vec::new();
        for w in &want {
            match spans.last_mut() {
                Some(last) if w.0 <= last.1 + crate::pageindex::PAGE_GAP => {
                    if w.1 > last.1 {
                        last.1 = w.1;
                    }
                }
                _ => spans.push((w.0, w.1)),
            }
        }
        let mut bufs: Vec<(u64, Vec<u8>)> = Vec::with_capacity(spans.len());
        for (s, e) in spans {
            bufs.push((s, self.fetch_range(s, (e - s) as usize)?));
        }
        for (s, e, is_oi, rg, leaf) in want {
            let (bs, b) = bufs.iter().rev().find(|(bs, _)| *bs <= s).expect("span covers entry");
            let bytes = &b[(s - bs) as usize..(e - bs) as usize];
            if is_oi {
                match kore_parquet::decode_offset_index(bytes) {
                    Ok(v) => {
                        self.offsets.insert((rg, leaf), v);
                    }
                    Err(_) => {
                        self.offsets.clear();
                        return Ok(false);
                    }
                }
            } else if let Ok(cp) = kore_parquet::decode_column_index(bytes) {
                self.col_pages.insert((rg, leaf), cp);
            }
        }
        Ok(true)
    }

    /// Fetch the column chunks of `columns` in `row_groups` (`None` = all) and keep them, so later reads of those
    /// chunks are served from memory. Chunks closer than 8 KiB are fetched together (one request instead of two);
    /// chunks already held are not fetched again.
    pub fn prefetch(&mut self, columns: &[String], row_groups: Option<&[usize]>) -> Result<(), KoreError> {
        const GAP: u64 = 8 * 1024;
        let sd = self.meta.file_metadata().schema_descr_ptr();
        let roots: Vec<usize> = columns.iter().filter_map(|c| self.columns.iter().position(|n| n == c)).collect();
        let rgs: Vec<usize> =
            row_groups.map(|r| r.to_vec()).unwrap_or_else(|| (0..self.meta.num_row_groups()).collect());
        let mut ranges: Vec<(u64, u64)> = Vec::new();
        for &rg in &rgs {
            let m = self.meta.row_group(rg);
            for leaf in 0..sd.num_columns() {
                if roots.contains(&sd.get_column_root_idx(leaf)) {
                    let (s, l) = m.column(leaf).byte_range();
                    if s + l <= self.file_len
                        && !self.cache.iter().any(|(cs, b)| s >= *cs && s + l <= cs + b.len() as u64)
                    {
                        ranges.push((s, s + l));
                    }
                }
            }
        }
        ranges.sort_unstable();
        let mut merged: Vec<(u64, u64)> = Vec::new();
        for (s, e) in ranges {
            match merged.last_mut() {
                Some(last) if s <= last.1 + GAP => {
                    if e > last.1 {
                        last.1 = e;
                    }
                }
                _ => merged.push((s, e)),
            }
        }
        for (s, e) in merged {
            let b = self.store.get_range(&self.key, s, (e - s) as usize)?;
            self.cache.push((s, b));
        }
        Ok(())
    }
    /// Index of the column whose chunks are smallest (used when a query names
    /// no column at all, e.g. `SELECT COUNT(*) FROM t`).
    pub(crate) fn cheapest_column(&self) -> usize {
        let sd = self.meta.file_metadata().schema_descr();
        let mut size = vec![0i64; self.columns.len()];
        for rg in self.meta.row_groups() {
            for leaf in 0..sd.num_columns() {
                size[sd.get_column_root_idx(leaf)] += rg.column(leaf).compressed_size();
            }
        }
        (0..size.len()).min_by_key(|&i| size[i]).unwrap_or(0)
    }

    fn row_group_bytes(&self, rg: usize) -> i64 {
        self.meta.row_group(rg).compressed_size()
    }
}

/// How one lazy table was scanned for a query.
#[derive(Debug, Clone, PartialEq)]
pub struct TableScan {
    pub table: String,
    /// `None` = all columns.
    pub columns: Option<Vec<String>>,
    /// `None` = all row groups.
    pub row_groups: Option<Vec<usize>>,
    /// Bytes fetched from the store for this scan (footer not included).
    pub bytes_fetched: u64,
}

/// What a query did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PushdownReport {
    /// `Some(reason)` when every lazy table was loaded in full.
    pub full_load_reason: Option<String>,
    /// The pushed-down run failed and the query was re-run over full loads.
    pub retried_full: bool,
    pub scans: Vec<TableScan>,
    /// Bytes fetched from the store over all scans of this query.
    pub bytes_fetched: u64,
}

/// A `KqlContext` plus lazy object-store Parquet tables.
pub struct PushdownContext {
    /// Ordinary (eager) tables, views, UDFs.
    pub base: KqlContext,
    lazy: BTreeMap<String, LazyParquetTable>,
    last: Mutex<PushdownReport>,
    /// Skip row groups from statistics (on by default).
    prune: bool,
}

/// Per-table decision before reading.
enum Plan {
    /// Load every lazy table in full.
    Full(String),
    /// Load in full only the lazy tables the SQL text names (the query
    /// parsed and names no view, so no other lazy table can be read).
    FullNamed(String),
    /// table name -> (columns, row groups)
    Tables(Vec<(String, Vec<String>, Option<Vec<usize>>)>),
}

impl Default for PushdownContext {
    fn default() -> Self {
        Self::new()
    }
}

impl PushdownContext {
    pub fn new() -> Self {
        Self::with_base(KqlContext::new())
    }

    pub fn with_base(base: KqlContext) -> Self {
        Self { base, lazy: BTreeMap::new(), last: Mutex::new(PushdownReport::default()), prune: true }
    }

    /// Turn row-group skipping from statistics on or off (projection pushdown
    /// stays on either way).
    pub fn set_row_group_pruning(&mut self, on: bool) {
        self.prune = on;
    }

    /// Register `key` of `store` as a lazy Parquet table (fetches the footer).
    pub fn register_parquet(&mut self, name: &str, store: Arc<dyn ObjectStore>, key: &str) -> Result<(), KoreError> {
        let t = LazyParquetTable::open(store, key)?;
        self.lazy.insert(name.to_string(), t);
        Ok(())
    }

    /// Register an `s3://bucket/key.parquet` URL served by `store`.
    pub fn register_url(&mut self, name: &str, url: &str, store: Arc<dyn ObjectStore>) -> Result<(), KoreError> {
        if !url.starts_with("s3://") {
            return Err(KoreError::InvalidArgument(format!("not an s3:// url: {url}")));
        }
        let key = crate::cloud::s3_key(url);
        if crate::cloud::object_format(key) != Some(crate::cloud::ObjectFormat::Parquet) {
            return Err(KoreError::InvalidArgument(format!("lazy registration needs a .parquet key: {url}")));
        }
        self.register_parquet(name, store, key)
    }

    pub fn lazy_table(&self, name: &str) -> Option<&LazyParquetTable> {
        self.lazy.get(name)
    }

    /// Report of the last `query` call.
    pub fn last_report(&self) -> PushdownReport {
        self.last.lock().map(|r| r.clone()).unwrap_or_default()
    }

    /// Run `sql`, fetching only the columns (and row groups) it needs.
    pub fn query(&self, sql: &str) -> Result<DataBlock, KoreError> {
        let (res, rep) = self.query_with_report(sql);
        if let Ok(mut l) = self.last.lock() {
            *l = rep;
        }
        res
    }

    /// Run `sql` over full loads of every lazy table (the behaviour before
    /// pushdown: whole objects, then the SQL).
    pub fn query_full(&self, sql: &str) -> (Result<DataBlock, KoreError>, PushdownReport) {
        self.query_full_of(sql, None)
    }

    /// Like `query_full`, but with `only` set, load only those lazy tables.
    fn query_full_of(
        &self,
        sql: &str,
        only: Option<&HashSet<String>>,
    ) -> (Result<DataBlock, KoreError>, PushdownReport) {
        let mut rep = PushdownReport::default();
        let mut ctx = self.base.clone();
        for (name, t) in &self.lazy {
            if let Some(o) = only {
                if !o.contains(&name.to_lowercase()) {
                    continue;
                }
            }
            match t.read(None, None) {
                Ok((b, n)) => {
                    rep.bytes_fetched += n;
                    rep.scans.push(TableScan {
                        table: name.clone(),
                        columns: None,
                        row_groups: None,
                        bytes_fetched: n,
                    });
                    ctx.register(name.clone(), b);
                }
                Err(e) => return (Err(e), rep),
            }
        }
        (ctx.query(sql), rep)
    }

    pub fn query_with_report(&self, sql: &str) -> (Result<DataBlock, KoreError>, PushdownReport) {
        let plan = self.plan(sql);
        let tables = match plan {
            Plan::Full(reason) => {
                let (r, mut rep) = self.query_full(sql);
                rep.full_load_reason = Some(reason);
                return (r, rep);
            }
            Plan::FullNamed(reason) => {
                let words = sql_words(sql);
                let (r, mut rep) = self.query_full_of(sql, Some(&words));
                match r {
                    Ok(b) => {
                        rep.full_load_reason = Some(reason);
                        return (Ok(b), rep);
                    }
                    // any error: answer exactly as the old path would
                    Err(_) => {
                        let (r, full) = self.query_full(sql);
                        rep.full_load_reason = Some(reason);
                        rep.retried_full = true;
                        rep.bytes_fetched += full.bytes_fetched;
                        rep.scans.extend(full.scans);
                        return (r, rep);
                    }
                }
            }
            Plan::Tables(t) => t,
        };
        let mut rep = PushdownReport::default();
        let mut ctx = self.base.clone();
        let mut read_failed = false;
        for (name, cols, rgs) in tables {
            let t = &self.lazy[&name];
            match t.read(Some(&cols), rgs.as_deref()) {
                Ok((b, n)) => {
                    rep.bytes_fetched += n;
                    rep.scans.push(TableScan {
                        table: name.clone(),
                        columns: Some(cols),
                        row_groups: rgs,
                        bytes_fetched: n,
                    });
                    ctx.register(name, b);
                }
                Err(_) => {
                    read_failed = true;
                    break;
                }
            }
        }
        let res =
            if read_failed { Err(KoreError::InvalidArgument("pushdown read failed".into())) } else { ctx.query(sql) };
        match res {
            Ok(b) => (Ok(b), rep),
            Err(_) => {
                // Same result or error as without pushdown.
                let (r, full) = self.query_full(sql);
                rep.retried_full = true;
                rep.bytes_fetched += full.bytes_fetched;
                rep.scans.extend(full.scans);
                (r, rep)
            }
        }
    }

    /// The column / row-group plan for `sql` (public for tests and EXPLAIN-like use).
    pub fn plan_columns(&self, sql: &str) -> Result<Vec<(String, Vec<String>, Option<Vec<usize>>)>, String> {
        match self.plan(sql) {
            Plan::Full(r) | Plan::FullNamed(r) => Err(r),
            Plan::Tables(t) => Ok(t),
        }
    }

    fn plan(&self, sql: &str) -> Plan {
        let head = leading_keyword(sql);
        if head != "SELECT" && head != "WITH" {
            return Plan::Full(format!("statement kind '{head}'"));
        }
        let q = match kore_sql::parse_query_opts(sql.trim(), self.base.dquote_strings()) {
            Ok(q) => q,
            Err(_) => return Plan::Full("parse error".into()),
        };
        let words = sql_words(sql);
        if let Some(v) = words.iter().find(|w| self.base.view_exists(w)) {
            return Plan::Full(format!("view '{v}' in query"));
        }
        if let Some(r) = implicit_all_columns(&q) {
            return Plan::FullNamed(r);
        }
        let single = single_table_stmt(&q);
        let mut out = Vec::new();
        for (name, t) in &self.lazy {
            if !words.contains(&name.to_lowercase()) {
                continue;
            }
            let mut idx: Vec<usize> =
                (0..t.columns.len()).filter(|&i| words.contains(&t.columns[i].to_lowercase())).collect();
            if idx.is_empty() {
                idx.push(t.cheapest_column());
            }
            let cols = idx.iter().map(|&i| t.columns[i].clone()).collect();
            let rgs = match single {
                Some(s) if self.prune && s.from.name.eq_ignore_ascii_case(name) => prune_row_groups(t, s),
                _ => None,
            };
            out.push((name.clone(), cols, rgs));
        }
        Plan::Tables(out)
    }
}

// ── SQL text: words and quoted names ─────────────────────────────────────────

/// First keyword of the statement (upper case), skipping whitespace, comments
/// and opening parentheses.
fn leading_keyword(sql: &str) -> String {
    let mut s = sql.trim_start();
    loop {
        if let Some(r) = s.strip_prefix("--") {
            s = r.split_once('\n').map(|(_, b)| b).unwrap_or("").trim_start();
        } else if let Some(r) = s.strip_prefix("/*") {
            s = r.split_once("*/").map(|(_, b)| b).unwrap_or("").trim_start();
        } else if let Some(r) = s.strip_prefix('(') {
            s = r.trim_start();
        } else {
            break;
        }
    }
    s.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect::<String>().to_ascii_uppercase()
}

/// Every word (run of letters, digits, `_`) and every quoted string's content
/// (`"..."`, `` `...` ``, `'...'`, `[...]`) in `sql`, lower-cased. A superset
/// of the names the query can refer to.
pub fn sql_words(sql: &str) -> HashSet<String> {
    let mut out = HashSet::new();
    let chars: Vec<char> = sql.chars().collect();
    let mut i = 0;
    let mut word = String::new();
    while i < chars.len() {
        let c = chars[i];
        let close = match c {
            '"' => Some('"'),
            '`' => Some('`'),
            '\'' => Some('\''),
            '[' => Some(']'),
            _ => None,
        };
        if let Some(close) = close {
            if !word.is_empty() {
                out.insert(word.to_lowercase());
                word.clear();
            }
            let mut q = String::new();
            i += 1;
            while i < chars.len() {
                if chars[i] == close {
                    if close != ']' && i + 1 < chars.len() && chars[i + 1] == close {
                        q.push(close);
                        i += 2;
                        continue;
                    }
                    break;
                }
                q.push(chars[i]);
                i += 1;
            }
            // the content as one name, and the words inside it
            for w in sql_words_plain(&q) {
                out.insert(w);
            }
            out.insert(q.to_lowercase());
            i += 1;
            continue;
        }
        if c.is_alphanumeric() || c == '_' {
            word.push(c);
        } else if !word.is_empty() {
            out.insert(word.to_lowercase());
            word.clear();
        }
        i += 1;
    }
    if !word.is_empty() {
        out.insert(word.to_lowercase());
    }
    out
}

fn sql_words_plain(s: &str) -> Vec<String> {
    s.split(|c: char| !(c.is_alphanumeric() || c == '_')).filter(|w| !w.is_empty()).map(|w| w.to_lowercase()).collect()
}

// ── AST checks ───────────────────────────────────────────────────────────────

/// Every statement of the query, nested ones included (cloned).
fn all_stmts(q: &Query) -> Vec<SelectStmt> {
    let mut todo: Vec<SelectStmt> = Vec::new();
    for c in &q.ctes {
        todo.push(c.body.clone());
    }
    if let Some(b) = &q.body {
        todo.push(b.clone());
    }
    for (_, s) in &q.set_ops {
        todo.push(s.clone());
    }
    let mut out = Vec::new();
    while let Some(s) = todo.pop() {
        if let Some(sub) = &s.from.subquery {
            todo.push((**sub).clone());
        }
        for j in &s.joins {
            if let Some(sub) = &j.table.subquery {
                todo.push((**sub).clone());
            }
        }
        for (_, arm) in &s.set_ops {
            todo.push(arm.clone());
        }
        for_each_expr(&s, &mut |e| match e {
            Expr::ScalarSubquery(x)
            | Expr::Exists { subquery: x, .. }
            | Expr::InSubquery { subquery: x, .. }
            | Expr::QuantSubquery { subquery: x, .. } => todo.push((**x).clone()),
            _ => {}
        });
        out.push(s);
    }
    out
}

/// Visit every expression node of one statement's own clauses (not nested statements).
fn for_each_expr(s: &SelectStmt, f: &mut dyn FnMut(&Expr)) {
    let mut own = s.clone();
    own.set_ops.clear();
    own.from.subquery = None;
    for j in &mut own.joins {
        j.table.subquery = None;
    }
    kore_sql::ast_walk::walk_stmt(&own, false, f);
    for lv in &s.lateral_views {
        kore_sql::ast_walk::walk_expr(&lv.expr, false, f);
    }
    for j in &s.joins {
        if let Some(p) = &j.push_filter {
            kore_sql::ast_walk::walk_expr(p, false, f);
        }
    }
    if let Some(p) = &s.from.push_filter {
        kore_sql::ast_walk::walk_expr(p, false, f);
    }
}

fn is_star(e: &Expr) -> bool {
    matches!(e, Expr::Star) || matches!(e, Expr::Col(c) if c == "*") || matches!(e, Expr::QualCol(_, c) if c == "*")
}

/// `COUNT(*)`-style nodes: a count whose argument is `*`.
fn count_star_args(e: &Expr) -> usize {
    let one = |x: &Expr| usize::from(matches!(x, Expr::Star) || matches!(x, Expr::Col(c) if c == "*"));
    match e {
        Expr::Agg { func: AggFunc::Count, expr } => one(expr),
        Expr::AggX { name, args, .. } if name.eq_ignore_ascii_case("COUNT") && args.len() == 1 => one(&args[0]),
        Expr::Window { func: WindowFn::Agg { func: AggFunc::Count, expr }, .. } => one(expr),
        Expr::Window { func: WindowFn::AggX { name, args, .. }, .. }
            if name.eq_ignore_ascii_case("COUNT") && args.len() == 1 =>
        {
            one(&args[0])
        }
        _ => 0,
    }
}

/// `Some(reason)` when the query can use columns it does not name.
fn implicit_all_columns(q: &Query) -> Option<String> {
    for s in all_stmts(q) {
        if s.projections.iter().any(|p| matches!(p, Projection::Star)) {
            return Some("SELECT *".into());
        }
        if s.joins.iter().any(|j| j.natural) {
            return Some("NATURAL JOIN".into());
        }
        if s.pivot.is_some() || s.unpivot.is_some() {
            return Some("PIVOT/UNPIVOT".into());
        }
        let tables = std::iter::once(&s.from).chain(s.joins.iter().map(|j| &j.table));
        for t in tables {
            if !t.col_aliases.is_empty() && t.subquery.is_none() && t.values.is_none() {
                return Some("positional column aliases on a table".into());
            }
        }
        let (mut stars, mut counted) = (0usize, 0usize);
        for_each_expr(&s, &mut |e| {
            if is_star(e) {
                stars += 1;
            }
            counted += count_star_args(e);
        });
        if stars != counted {
            return Some("* outside COUNT(*)".into());
        }
    }
    for o in &q.order_by {
        if kore_sql::ast_walk::any_node(&o.expr, &|e| is_star(e)) {
            return Some("* in ORDER BY".into());
        }
    }
    None
}

/// The query's only statement when it is a plain single-table SELECT with no
/// CTE, set operation, join, FROM subquery, VALUES, LATERAL VIEW or subquery
/// expression.
pub(crate) fn single_table_stmt(q: &Query) -> Option<&SelectStmt> {
    if !q.ctes.is_empty() || !q.set_ops.is_empty() {
        return None;
    }
    let s = q.body.as_ref()?;
    if !s.set_ops.is_empty()
        || !s.joins.is_empty()
        || s.from.subquery.is_some()
        || s.from.values.is_some()
        || !s.lateral_views.is_empty()
        || s.pivot.is_some()
        || s.unpivot.is_some()
    {
        return None;
    }
    let mut sub = false;
    for_each_expr(s, &mut |e| {
        if matches!(
            e,
            Expr::ScalarSubquery(_) | Expr::Exists { .. } | Expr::InSubquery { .. } | Expr::QuantSubquery { .. }
        ) {
            sub = true;
        }
    });
    if sub {
        None
    } else {
        Some(s)
    }
}

// ── Row-group pruning from Parquet statistics (docs/ZONE_MAPS.md) ───────────

/// Leaf index of a top-level column with exactly one flat leaf, matched by
/// name case-insensitively and uniquely.
pub(crate) fn flat_leaf(t: &LazyParquetTable, name: &str) -> Option<(usize, usize)> {
    let hits: Vec<usize> = (0..t.columns.len()).filter(|&i| t.columns[i].eq_ignore_ascii_case(name)).collect();
    if hits.len() != 1 {
        return None;
    }
    let root = hits[0];
    let sd = t.meta.file_metadata().schema_descr();
    let leaves: Vec<usize> = (0..sd.num_columns()).filter(|&l| sd.get_column_root_idx(l) == root).collect();
    if leaves.len() != 1 {
        return None;
    }
    let d = sd.column(leaves[0]);
    if d.path().parts().len() != 1 || d.max_rep_level() != 0 {
        return None;
    }
    Some((root, leaves[0]))
}

const MIN_DAY: i64 = -719_528; // 0000-01-01
const MAX_DAY: i64 = 2_932_896; // 9999-12-31

/// Statistics of column `name` in row group `rg`, in the domain the engine
/// compares the decoded values in. `None` when anything is not certain: the
/// column is not a flat leaf, the Arrow type it decodes to is not one
/// kore-parquet decodes faithfully, or the statistics are absent. Min/max are
/// dropped (null count kept) when they are missing, NaN, inexact (truncated),
/// deprecated (byte arrays), or the column order is not type-defined.
pub(crate) fn rg_col_stats(t: &LazyParquetTable, rg: usize, name: &str) -> Option<ColStats> {
    use parquet::file::statistics::Statistics as S;
    let (root, leaf) = flat_leaf(t, name)?;
    let chunk = t.meta.row_group(rg).column(leaf);
    let rows = u64::try_from(t.meta.row_group(rg).num_rows()).ok()?;
    let st = chunk.statistics()?;
    let nulls = st.null_count_opt();
    let b = match st {
        S::Int32(s) => Bounds::I32(s.min_opt().zip(s.max_opt()).map(|(a, b)| (*a, *b))),
        S::Int64(s) => Bounds::I64(s.min_opt().zip(s.max_opt()).map(|(a, b)| (*a, *b))),
        S::Float(s) => Bounds::F32(s.min_opt().zip(s.max_opt()).map(|(a, b)| (*a, *b))),
        S::Double(s) => Bounds::F64(s.min_opt().zip(s.max_opt()).map(|(a, b)| (*a, *b))),
        S::Boolean(s) => Bounds::Bool(s.min_opt().zip(s.max_opt()).map(|(a, b)| (*a, *b))),
        S::ByteArray(s) => Bounds::Bytes(
            s.min_bytes_opt().zip(s.max_bytes_opt()),
            !st.is_min_max_deprecated() && s.min_is_exact() && s.max_is_exact(),
        ),
        _ => Bounds::Other,
    };
    let domain = typed_domain(t, root, leaf, b)?;
    Some(ColStats { domain, nulls, rows })
}

/// Min / max of a column in a chunk (row group or page), as stored for the physical type.
pub(crate) enum Bounds<'a> {
    I32(Option<(i32, i32)>),
    I64(Option<(i64, i64)>),
    F32(Option<(f32, f32)>),
    F64(Option<(f64, f64)>),
    Bool(Option<(bool, bool)>),
    /// byte-array bounds, and whether they may be used (not deprecated / truncated for row-group statistics)
    Bytes(Option<(&'a [u8], &'a [u8])>, bool),
    Other,
}

/// The value domain of leaf `leaf` (root `root`) of `t` for `b`, in the domain the engine compares the decoded
/// values in. `None` = no statistics may be used for this column at all; `Some(None)` = range unknown (the null
/// count may still be used). Min/max are dropped when missing, NaN, not usable (byte arrays), or the column order
/// is not type-defined.
pub(crate) fn typed_domain(t: &LazyParquetTable, root: usize, leaf: usize, b: Bounds<'_>) -> Option<Option<Domain>> {
    use arrow_schema::DataType as A;
    use parquet::basic::{ColumnOrder, LogicalType, SortOrder, TimeUnit, Type as Phys};
    let atype = t.arrow_types.as_ref()?.get(root)?.clone();
    let desc = t.meta.file_metadata().schema_descr().column(leaf);
    let phys = desc.physical_type();
    let logical = desc.logical_type_ref();
    let order = t.meta.file_metadata().column_order(leaf);
    let defined = matches!(order, ColumnOrder::TYPE_DEFINED_ORDER(_));
    let domain: Option<Domain> = match (&atype, b) {
        (A::Int8 | A::Int16 | A::Int32 | A::Int64, Bounds::I32(s)) if phys == Phys::INT32 => {
            s.map(|(a, b)| Domain::Int { lo: a as i64, hi: b as i64 })
        }
        (A::Int64, Bounds::I64(s)) if phys == Phys::INT64 => s.map(|(a, b)| Domain::Int { lo: a, hi: b }),
        (A::Float32, Bounds::F32(s)) if phys == Phys::FLOAT && defined => s
            .filter(|(a, b)| !a.is_nan() && !b.is_nan())
            .map(|(a, b)| Domain::Float { lo: a as f64, hi: b as f64, nan_free: false }),
        (A::Float64, Bounds::F64(s)) if phys == Phys::DOUBLE && defined => {
            s.filter(|(a, b)| !a.is_nan() && !b.is_nan()).map(|(a, b)| Domain::Float { lo: a, hi: b, nan_free: false })
        }
        (A::Boolean, Bounds::Bool(s)) if phys == Phys::BOOLEAN => s.map(|(a, b)| Domain::Bool { lo: a, hi: b }),
        (A::Utf8 | A::LargeUtf8, Bounds::Bytes(s, usable)) if phys == Phys::BYTE_ARRAY => {
            let ok = order == ColumnOrder::TYPE_DEFINED_ORDER(SortOrder::UNSIGNED) && usable;
            match (ok, s) {
                (true, Some((a, b))) => {
                    Some(Domain::Text { lo: a.to_vec(), hi: b.to_vec(), inst: prefix_instants(a, b) })
                }
                _ => None,
            }
        }
        (A::Date32, Bounds::I32(s)) if phys == Phys::INT32 && matches!(logical, Some(LogicalType::Date)) => s
            .map(|(a, b)| (a as i64, b as i64))
            .filter(|(a, b)| *a >= MIN_DAY && *b <= MAX_DAY)
            .map(|(a, b)| Domain::Text {
                lo: kore_sql::datetime::fmt_date(a).into_bytes(),
                hi: kore_sql::datetime::fmt_date(b).into_bytes(),
                inst: Some(((a, 0, 0), (b, 0, 0))),
            }),
        (A::Timestamp(_, _), Bounds::I64(s)) if phys == Phys::INT64 => {
            let Some(LogicalType::Timestamp(ts)) = logical else { return None };
            // the reader converts to the Arrow unit; the instant does not change
            let per_sec: i64 = match ts.unit {
                TimeUnit::MILLIS => 1_000,
                TimeUnit::MICROS => 1_000_000,
                TimeUnit::NANOS => 1_000_000_000,
            };
            let inst = |v: i64| -> Inst {
                let secs = v.div_euclid(per_sec);
                ((secs.div_euclid(86_400)), secs.rem_euclid(86_400), v.rem_euclid(per_sec) * (1_000_000_000 / per_sec))
            };
            s.map(|(a, b)| (inst(a), inst(b))).filter(|(a, b)| a.0 >= MIN_DAY && b.0 <= MAX_DAY).map(|(a, b)| {
                let secs_text = |x: Inst| kore_sql::datetime::fmt_ts(x.0, x.1, 0);
                // every decoded value is "YYYY-MM-DD HH:MM:SS" plus an optional
                // fraction of at most 9 digits, so these bound it byte-wise
                Domain::Text {
                    lo: secs_text(a).into_bytes(),
                    hi: format!("{}.999999999", secs_text(b)).into_bytes(),
                    inst: Some((a, b)),
                }
            })
        }
        (
            A::Int8
            | A::Int16
            | A::Int32
            | A::Int64
            | A::Float32
            | A::Float64
            | A::Boolean
            | A::Utf8
            | A::LargeUtf8
            | A::Date32,
            _,
        ) => None,
        (A::Timestamp(..), _) if phys == Phys::INT64 => None,
        _ => return None,
    };
    Some(domain)
}

/// Row groups of `t` whose statistics allow some row to make `w` TRUE.
/// Unlike [`prune_row_groups`] the list may be empty (the whole object can be skipped).
pub(crate) fn row_groups_may_match(t: &LazyParquetTable, w: &Expr) -> Vec<usize> {
    (0..t.meta.num_row_groups()).filter(|&rg| may_match(w, &|c: &str| rg_col_stats(t, rg, c))).collect()
}

/// Row groups that may hold a matching row; `None` = all (no pruning).
fn prune_row_groups(t: &LazyParquetTable, s: &SelectStmt) -> Option<Vec<usize>> {
    let w = s.where_clause.as_ref()?;
    // a SELECT alias with a column's name could shadow it; skip such names
    let shadowed: HashSet<String> = s
        .projections
        .iter()
        .filter_map(|p| match p {
            Projection::Expr { expr, alias: Some(a) } => {
                let same = matches!(expr, Expr::Col(c) | Expr::QualCol(_, c) if c.eq_ignore_ascii_case(a));
                if same {
                    None
                } else {
                    Some(a.to_lowercase())
                }
            }
            _ => None,
        })
        .collect();
    let n = t.meta.num_row_groups();
    let keep: Vec<usize> = (0..n)
        .filter(|&rg| {
            may_match(w, &|c: &str| if shadowed.contains(&c.to_lowercase()) { None } else { rg_col_stats(t, rg, c) })
        })
        .collect();
    if keep.len() == n {
        return None;
    }
    if keep.is_empty() {
        let smallest = (0..n).min_by_key(|&rg| t.row_group_bytes(rg))?;
        return Some(vec![smallest]);
    }
    Some(keep)
}

#[cfg(test)]
#[path = "pushdown_tests.rs"]
mod tests;
