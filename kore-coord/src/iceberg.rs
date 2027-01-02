//! Read an Apache Iceberg table snapshot (format v1/v2, Parquet data files) into one table
//! (docs/ICEBERG.md).
//!
//! 1. `kore_iceberg::table` reads the metadata, the snapshot's manifest list and manifests.
//! 2. With a filter, manifests whose partition summaries and data files whose partition values or
//!    column bounds prove that no row can match are skipped. Partition transforms are understood:
//!    identity, `bucket[N]` (`col = x` / `col IN (..)`), `year` / `month` / `day` / `hour`, `truncate[W]`.
//! 3. Position delete files that may apply to a kept data file (same partition, data sequence number not
//!    below the data file's, `file_path` bounds) are read; their positions are dropped from that file.
//!    Equality deletes are refused with an error.
//! 4. The data files are scanned like a prefix scan ([`crate::scan`]): row-group statistics, the integer
//!    probe, only the needed column chunks. Columns are matched by Iceberg field id, so renamed and
//!    added columns read correctly (a file without a column gives NULLs, or its identity partition value).
//!
//! The result equals `SELECT <columns> FROM <snapshot> WHERE <filter>` of Spark / Trino.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use kore_core::{ColumnData, DataBlock, KoreError};
use kore_iceberg::table::{
    self, apply_transform, decode_bound, result_type, DataFile, Datum, Field, FieldSummary, IceType, PartitionSpec,
    SnapshotSel, TableMetadata, Transform, CONTENT_EQUALITY_DELETES,
};
use kore_object_store::ObjectStore;
use kore_sql::ast::{BinOpKind, Expr};
use kore_sql::datetime as dt;

use crate::pushdown::{sql_words, LazyParquetTable};
use crate::scan::{parse_filter, scan_objects_ext, Fill, ObjExtra, OutField, PrefixScan, PrefixScanReport};
use crate::stats_prune::{literal, may_match, prefix_instants, ColStats, Domain, Lit};

/// What to read from a table.
#[derive(Debug, Clone)]
pub struct IcebergScan {
    pub snapshot: SnapshotSel,
    /// Table column names (any case); `None` = every top-level column of a supported type.
    pub columns: Option<Vec<String>>,
    /// A SQL boolean expression over the table's columns (the text after WHERE).
    pub filter: Option<String>,
    pub threads: usize,
    /// Skip manifests, data files and row groups by partition values and statistics (off = read all).
    pub prune: bool,
    /// Read the filter's integer columns first and skip a file when no row passes them.
    pub probe: bool,
    pub tail_guess: u64,
    /// A name for the store (e.g. `s3://bucket`): manifest lists and manifests read once are kept in memory
    /// for later reads in this process (they never change). `None` = read them every time.
    pub cache_scope: Option<String>,
}

impl Default for IcebergScan {
    fn default() -> Self {
        let p = PrefixScan::default();
        Self {
            snapshot: SnapshotSel::Current,
            columns: None,
            filter: None,
            threads: p.threads,
            prune: true,
            probe: true,
            tail_guess: p.tail_guess,
            cache_scope: None,
        }
    }
}

/// Numbers of one read.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct IcebergReport {
    pub snapshot_id: Option<i64>,
    pub schema_id: i32,
    pub manifests: usize,
    pub manifests_skipped: usize,
    /// Live data files of the snapshot / of them, skipped by partition values or column bounds.
    pub data_files: usize,
    pub data_files_skipped: usize,
    /// Position delete files that may apply to the kept data files (all read), and the positions in them
    /// that apply to a kept data file.
    pub delete_files_read: usize,
    pub deleted_positions: usize,
    /// metadata file read, and the position delete files applied (evidence records, docs/DIRECTION.md P1)
    pub metadata_key: String,
    pub delete_files: Vec<String>,
    pub plan_ms: f64,
    pub deletes_ms: f64,
    /// The scan of the kept data files.
    pub scan: PrefixScanReport,
}

fn err(m: impl Into<String>) -> KoreError {
    KoreError::InvalidArgument(format!("iceberg: {}", m.into()))
}

/// Read the snapshot `opts.snapshot` of the table whose metadata file is `metadata_key` in `store`.
/// `key_of` turns a path written in the table's metadata (`s3://bucket/..`, `file:/..`) into a key of `store`.
pub fn scan_iceberg(
    store: Arc<dyn ObjectStore>,
    metadata_key: &str,
    key_of: &(dyn Fn(&str) -> Result<String, KoreError> + Sync),
    opts: &IcebergScan,
) -> Result<(DataBlock, IcebergReport), KoreError> {
    let t0 = Instant::now();
    let text = store.get(metadata_key).map_err(|e| err(format!("{metadata_key}: {e}")))?;
    let meta = TableMetadata::parse(&String::from_utf8_lossy(&text))?;
    let snap = meta.snapshot(&opts.snapshot)?;
    let schema = meta.snapshot_schema(snap, &opts.snapshot).clone();
    let mut rep = IcebergReport {
        snapshot_id: snap.map(|s| s.id),
        schema_id: schema.id,
        metadata_key: metadata_key.to_string(),
        ..Default::default()
    };

    // output columns and the columns the filter reads
    let out: Vec<&Field> = match &opts.columns {
        Some(cols) => cols
            .iter()
            .map(|c| {
                schema.field_by_name(c).ok_or_else(|| {
                    err(format!(
                        "column {c} is not in the table (columns: {})",
                        schema.fields.iter().map(|f| f.name.as_str()).collect::<Vec<_>>().join(", ")
                    ))
                })
            })
            .collect::<Result<_, _>>()?,
        None => schema.fields.iter().filter(|f| !matches!(f.ty, IceType::Nested(_))).collect(),
    };
    if let Some(f) = out.iter().find(|f| matches!(f.ty, IceType::Nested(_))) {
        return Err(err(format!("column {} is a nested type; only top-level primitive columns are read", f.name)));
    }
    let filter = match &opts.filter {
        Some(f) if !f.trim().is_empty() => Some((f.clone(), parse_filter(f)?, sql_words(f))),
        _ => None,
    };
    let mut read: Vec<&Field> = out.clone();
    if let Some((_, _, words)) = &filter {
        for f in &schema.fields {
            if words.contains(&f.name.to_lowercase()) && !read.iter().any(|r| r.id == f.id) {
                if matches!(f.ty, IceType::Nested(_)) {
                    return Err(err(format!("the filter reads nested column {}", f.name)));
                }
                read.push(f);
            }
        }
    }
    let out_names: Vec<String> = out.iter().map(|f| f.name.clone()).collect();

    let pruner = Pruner { schema: &schema, filter: filter.as_ref().filter(|_| opts.prune).map(|f| &f.1) };
    let pruned_early = AtomicUsize::new(0);
    let plan = table::plan_files(
        store.as_ref(),
        &meta,
        &opts.snapshot,
        key_of,
        &|m, spec| pruner.manifest(&m.partitions, spec),
        &|f| {
            let k = pruner.file(f, meta.spec(f.spec_id));
            if !k && f.content == table::CONTENT_DATA {
                pruned_early.fetch_add(1, Ordering::Relaxed);
            }
            k
        },
        opts.threads,
        opts.cache_scope.as_deref(),
    )?;
    rep.manifests = plan.manifests;
    rep.manifests_skipped = plan.manifests_skipped;
    let early = pruned_early.load(Ordering::Relaxed);
    rep.data_files = plan.data_files.len() + early;
    let kept: Vec<&DataFile> = plan.data_files.iter().filter(|f| pruner.file(f, meta.spec(f.spec_id))).collect();
    rep.data_files_skipped = rep.data_files - kept.len();
    if let Some(f) = kept.iter().find(|f| !f.format.eq_ignore_ascii_case("PARQUET")) {
        return Err(err(format!("data file {} is {}; only Parquet data files are read", f.path, f.format)));
    }
    rep.plan_ms = t0.elapsed().as_secs_f64() * 1e3;

    let fields: Arc<Vec<OutField>> = Arc::new(
        read.iter().map(|f| OutField { name: f.name.clone(), id: Some(f.id), null: null_fill(&f.ty) }).collect(),
    );
    if kept.is_empty() {
        let block = DataBlock {
            columns: fields.iter().filter(|f| out_names.contains(&f.name)).map(|f| f.null.column(&f.name, 0)).collect(),
            num_rows: 0,
        };
        return Ok((block, rep));
    }

    // position deletes
    let t1 = Instant::now();
    let deleted = read_deletes(&store, key_of, &kept, &plan.delete_files, opts, &mut rep)?;
    rep.deletes_ms = t1.elapsed().as_secs_f64() * 1e3;

    let mut work = Vec::with_capacity(kept.len());
    let mut extras = Vec::with_capacity(kept.len());
    for (i, f) in kept.iter().enumerate() {
        work.push((key_of(&f.path)?, f.file_size.max(0) as u64, None));
        extras.push(ObjExtra {
            fields: fields.clone(),
            consts: identity_consts(f, meta.spec(f.spec_id), &read),
            deleted: deleted.get(&i).cloned(),
        });
    }
    let popts = PrefixScan {
        columns: Some(out_names),
        filter: opts.filter.clone().filter(|f| !f.trim().is_empty()),
        threads: opts.threads,
        prune: opts.prune,
        tail_guess: opts.tail_guess,
        probe: opts.probe,
        ..Default::default()
    };
    let (block, srep) = scan_objects_ext(store, &[], work, Some(&extras), &popts, PrefixScanReport::default())?;
    rep.scan = srep;
    Ok((block, rep))
}

/// The NULL fill of a column of type `ty` (the column type the Parquet reader gives it).
fn null_fill(ty: &IceType) -> Fill {
    match ty {
        IceType::Int | IceType::Long => Fill::NullInt,
        IceType::Float | IceType::Double | IceType::Decimal { .. } => Fill::NullFloat,
        IceType::Boolean => Fill::NullBool,
        _ => Fill::NullText,
    }
}

/// Text of a timestamp as the Parquet reader writes it (micros or nanos since the epoch).
fn ts_text(v: i64, nanos: bool) -> String {
    let per = if nanos { 1_000_000_000 } else { 1_000_000 };
    let secs = v.div_euclid(per);
    let frac = v.rem_euclid(per);
    let (days, sod) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (hh, mm, ss) = (sod / 3600, (sod / 60) % 60, sod % 60);
    let d = dt::fmt_date(days);
    if frac == 0 {
        format!("{d} {hh:02}:{mm:02}:{ss:02}")
    } else {
        format!("{d} {hh:02}:{mm:02}:{ss:02}.{frac:0w$}", w = if nanos { 9 } else { 6 })
    }
}

/// Fills for columns a data file may lack that an identity partition field gives a value to.
fn identity_consts(f: &DataFile, spec: Option<&PartitionSpec>, read: &[&Field]) -> Vec<(usize, Fill)> {
    let Some(spec) = spec else { return vec![] };
    let mut out = Vec::new();
    for (pi, pf) in spec.fields.iter().enumerate() {
        if pf.transform != Transform::Identity {
            continue;
        }
        let Some(ri) = read.iter().position(|r| r.id == pf.source_id) else { continue };
        let fill = match (&read[ri].ty, f.partition.get(pi).cloned().flatten()) {
            (_, None) => continue,
            (IceType::Int | IceType::Long, Some(Datum::Int(v))) => Fill::Int(v),
            (IceType::Float | IceType::Double, Some(Datum::Float(v))) => Fill::Float(v),
            (IceType::Boolean, Some(Datum::Bool(v))) => Fill::Bool(v),
            (IceType::String, Some(Datum::Str(v))) => Fill::Text(v),
            (IceType::Date, Some(Datum::Int(v))) => Fill::Text(dt::fmt_date(v)),
            (IceType::Timestamp { nanos, .. }, Some(Datum::Int(v))) => Fill::Text(ts_text(v, *nanos)),
            _ => continue,
        };
        out.push((ri, fill));
    }
    out
}

/// Read the position delete files that may apply to `kept`; returns kept index -> sorted distinct positions.
fn read_deletes(
    store: &Arc<dyn ObjectStore>,
    key_of: &(dyn Fn(&str) -> Result<String, KoreError> + Sync),
    kept: &[&DataFile],
    deletes: &[DataFile],
    opts: &IcebergScan,
    rep: &mut IcebergReport,
) -> Result<HashMap<usize, Arc<Vec<u64>>>, KoreError> {
    if deletes.is_empty() {
        return Ok(HashMap::new());
    }
    // delete file index -> kept data files it may apply to
    let mut applies: HashMap<usize, HashSet<usize>> = HashMap::new();
    let index_of: HashMap<*const DataFile, usize> =
        deletes.iter().enumerate().map(|(i, d)| (d as *const _, i)).collect();
    for (ki, f) in kept.iter().enumerate() {
        for d in table::applicable_deletes(f, deletes) {
            if d.content == CONTENT_EQUALITY_DELETES {
                return Err(err(format!(
                    "equality delete file {} applies to {}; equality deletes are not supported",
                    d.path, f.path
                )));
            }
            applies.entry(index_of[&(d as *const _)]).or_default().insert(ki);
        }
    }
    if applies.is_empty() {
        return Ok(HashMap::new());
    }
    let path_ix: HashMap<&str, usize> = kept.iter().enumerate().map(|(i, f)| (f.path.as_str(), i)).collect();
    let todo: Vec<(usize, HashSet<usize>)> = applies.into_iter().collect();
    rep.delete_files_read = todo.len();
    let mut dfiles: Vec<String> = todo.iter().map(|(di, _)| deletes[*di].path.clone()).collect();
    dfiles.sort();
    rep.delete_files = dfiles;
    let next = AtomicUsize::new(0);
    let acc: Mutex<HashMap<usize, Vec<u64>>> = Mutex::new(HashMap::new());
    let first_err: Mutex<Option<KoreError>> = Mutex::new(None);
    let cols = vec!["file_path".to_string(), "pos".to_string()];
    std::thread::scope(|s| {
        for _ in 0..opts.threads.clamp(1, 1024).min(todo.len()) {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= todo.len() || first_err.lock().unwrap().is_some() {
                    return;
                }
                let (di, targets) = &todo[i];
                let d = &deletes[*di];
                let r =
                    (|| -> Result<Vec<(usize, u64)>, KoreError> {
                        let t = LazyParquetTable::open_sized(
                            store.clone(),
                            &key_of(&d.path)?,
                            d.file_size.max(0) as u64,
                            opts.tail_guess,
                        )?;
                        let names: Vec<String> =
                            cols.iter()
                                .map(|c| {
                                    t.columns().iter().find(|x| x.eq_ignore_ascii_case(c)).cloned().ok_or_else(|| {
                                        err(format!("position delete file {} has no {c} column", d.path))
                                    })
                                })
                                .collect::<Result<_, _>>()?;
                        let (b, _) = t.read(Some(&names), None)?;
                        let paths = &b.columns[0].data;
                        let ColumnData::Int64(pos) = &b.columns[1].data else {
                            return Err(err(format!("{}: pos is not an integer column", d.path)));
                        };
                        let mut got = Vec::new();
                        for (r, p) in pos.iter().enumerate() {
                            let (Some(p), Some(path)) = (p, text_at(paths, r)) else { continue };
                            if let Some(&ki) = path_ix.get(path) {
                                if targets.contains(&ki) && *p >= 0 {
                                    got.push((ki, *p as u64));
                                }
                            }
                        }
                        Ok(got)
                    })();
                match r {
                    Ok(got) => {
                        let mut a = acc.lock().unwrap();
                        for (ki, p) in got {
                            a.entry(ki).or_default().push(p);
                        }
                    }
                    Err(e) => {
                        first_err.lock().unwrap().get_or_insert(err(format!("delete file {}: {e}", d.path)));
                        return;
                    }
                }
            });
        }
    });
    if let Some(e) = first_err.into_inner().unwrap() {
        return Err(e);
    }
    let mut out = HashMap::new();
    for (ki, mut v) in acc.into_inner().unwrap() {
        v.sort_unstable();
        v.dedup();
        rep.deleted_positions += v.len();
        out.insert(ki, Arc::new(v));
    }
    Ok(out)
}

fn text_at(c: &ColumnData, r: usize) -> Option<&str> {
    match c {
        ColumnData::Str(v) => v[r].as_deref(),
        ColumnData::StrDict { codes, dict } => dict.get(codes[r] as usize).map(String::as_str),
        _ => None,
    }
}

// ─── pruning ─────────────────────────────────────────────────────────────────

/// Range of one partition field over a manifest (summary) or a file (lo == hi).
#[derive(Debug, Clone)]
enum Range {
    Unknown,
    AllNull,
    Values(Datum, Datum),
}

struct Pruner<'a> {
    schema: &'a table::TableSchema,
    filter: Option<&'a Expr>,
}

const DAY_MIN: i64 = -719_162; // 0001-01-01
const DAY_MAX: i64 = 2_932_896; // 9999-12-31

/// Text domain of the dates / timestamps on days `lo..=hi` (as the reader writes them).
fn day_text(lo: i64, hi: i64) -> Option<Domain> {
    if lo > hi || lo < DAY_MIN || hi > DAY_MAX {
        return None;
    }
    let mut h = dt::fmt_date(hi).into_bytes();
    h.push(0xff);
    Some(Domain::Text {
        lo: dt::fmt_date(lo).into_bytes(),
        hi: h,
        inst: Some(((lo, i64::MIN, i64::MIN), (hi, i64::MAX, i64::MAX))),
    })
}

fn day_of(ty: &IceType, v: i64) -> Option<i64> {
    match ty {
        IceType::Date => Some(v),
        IceType::Timestamp { nanos: false, .. } => Some(v.div_euclid(86_400_000_000)),
        IceType::Timestamp { nanos: true, .. } => Some(v.div_euclid(86_400_000_000_000)),
        _ => None,
    }
}

/// Domain of a source column of type `ty` whose values lie in `[lo, hi]` (bounds or identity partitions).
fn value_domain(ty: &IceType, lo: &Datum, hi: &Datum, nan_free: bool) -> Option<Domain> {
    match (ty, lo, hi) {
        (IceType::Int | IceType::Long, Datum::Int(a), Datum::Int(b)) => Some(Domain::Int { lo: *a, hi: *b }),
        (IceType::Float | IceType::Double, Datum::Float(a), Datum::Float(b)) if !a.is_nan() && !b.is_nan() => {
            Some(Domain::Float { lo: *a, hi: *b, nan_free })
        }
        (IceType::Boolean, Datum::Bool(a), Datum::Bool(b)) => Some(Domain::Bool { lo: *a, hi: *b }),
        (IceType::String, Datum::Str(a), Datum::Str(b)) => Some(Domain::Text {
            lo: a.as_bytes().to_vec(),
            hi: b.as_bytes().to_vec(),
            inst: prefix_instants(a.as_bytes(), b.as_bytes()),
        }),
        (IceType::Date | IceType::Timestamp { .. }, Datum::Int(a), Datum::Int(b)) => {
            day_text(day_of(ty, *a)?, day_of(ty, *b)?)
        }
        _ => None,
    }
}

/// Domain of a source column from a partition field's range (identity / temporal / truncate).
fn partition_domain(t: &Transform, ty: &IceType, lo: &Datum, hi: &Datum) -> Option<Domain> {
    let (Datum::Int(a), Datum::Int(b)) = (lo, hi) else {
        return match (t, lo, hi) {
            (Transform::Identity, _, _) => value_domain(ty, lo, hi, false),
            (Transform::Truncate(_), Datum::Str(a), Datum::Str(b)) => {
                let mut h = b.as_bytes().to_vec();
                h.push(0xff);
                Some(Domain::Text {
                    lo: a.as_bytes().to_vec(),
                    hi: h,
                    inst: prefix_instants(a.as_bytes(), b.as_bytes()),
                })
            }
            _ => None,
        };
    };
    let (a, b) = (*a, *b);
    let month_days = |mo: i64, last: bool| {
        let (y, m) = (1970 + mo.div_euclid(12), mo.rem_euclid(12) + 1);
        if last {
            table::days_from_civil(y, m, days_in_month(y, m))
        } else {
            table::days_from_civil(y, m, 1)
        }
    };
    let temporal = matches!(ty, IceType::Date | IceType::Timestamp { .. });
    match t {
        Transform::Identity => value_domain(ty, lo, hi, false),
        Transform::Truncate(w) if matches!(ty, IceType::Int | IceType::Long) => {
            Some(Domain::Int { lo: a, hi: b.saturating_add(*w as i64 - 1) })
        }
        Transform::Year if temporal => {
            day_text(table::days_from_civil(1970 + a, 1, 1), table::days_from_civil(1970 + b, 12, 31))
        }
        Transform::Month if temporal => day_text(month_days(a, false), month_days(b, true)),
        Transform::Day if temporal => day_text(a, b),
        Transform::Hour if temporal => day_text(a.div_euclid(24), b.div_euclid(24)),
        _ => None,
    }
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ => {
            if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 {
                29
            } else {
                28
            }
        }
    }
}

/// The source value a literal compares equal to, for hashing (`None` = cannot tell).
fn lit_datum(ty: &IceType, lit: &Lit) -> Option<Datum> {
    match (ty, lit) {
        (IceType::Int | IceType::Long, Lit::Int(v)) => Some(Datum::Int(*v)),
        (IceType::String, Lit::Str(s)) => Some(Datum::Str(s.clone())),
        (IceType::Date, Lit::Str(s)) => {
            let d = dt::parse(s)?;
            (d.secs == 0 && d.nanos == 0).then_some(Datum::Int(d.days))
        }
        (IceType::Timestamp { nanos: false, .. }, Lit::Str(s)) => {
            let d = dt::parse(s)?;
            (d.nanos % 1000 == 0).then(|| Datum::Int(d.days * 86_400_000_000 + d.secs * 1_000_000 + d.nanos / 1000))
        }
        _ => None,
    }
}

fn col_of(e: &Expr) -> Option<&str> {
    match e {
        Expr::Col(c) | Expr::QualCol(_, c) => Some(c.rsplit('.').next().unwrap_or(c)),
        _ => None,
    }
}

impl Pruner<'_> {
    /// May a row of a manifest with these partition summaries match?
    fn manifest(&self, parts: &[FieldSummary], spec: &PartitionSpec) -> bool {
        let Some(w) = self.filter else { return true };
        if parts.len() != spec.fields.len() {
            return true;
        }
        let ranges: Vec<Range> = spec
            .fields
            .iter()
            .zip(parts)
            .map(|(pf, s)| {
                let Some(src) = self.schema.field(pf.source_id) else { return Range::Unknown };
                let rt = result_type(&pf.transform, &src.ty);
                match (&s.lower, &s.upper) {
                    (Some(l), Some(u)) => match (decode_bound(&rt, l), decode_bound(&rt, u)) {
                        (Some(a), Some(b)) => Range::Values(a, b),
                        _ => Range::Unknown,
                    },
                    (None, None) if s.contains_null => Range::AllNull,
                    _ => Range::Unknown,
                }
            })
            .collect();
        self.may(w, spec, &ranges, None)
    }

    /// May a row of this data file match?
    fn file(&self, f: &DataFile, spec: Option<&PartitionSpec>) -> bool {
        let Some(w) = self.filter else { return true };
        let empty = PartitionSpec { id: f.spec_id, fields: vec![] };
        let spec = spec.unwrap_or(&empty);
        let ranges: Vec<Range> = spec
            .fields
            .iter()
            .enumerate()
            .map(|(i, _)| match f.partition.get(i) {
                Some(Some(d)) => Range::Values(d.clone(), d.clone()),
                Some(None) => Range::AllNull,
                None => Range::Unknown,
            })
            .collect();
        self.may(w, spec, &ranges, Some(f))
    }

    fn may(&self, w: &Expr, spec: &PartitionSpec, ranges: &[Range], file: Option<&DataFile>) -> bool {
        let stats = |c: &str| -> Option<ColStats> {
            let fld = self.schema.field_by_name(c)?;
            let rows = file.map(|f| f.record_count.max(0) as u64).unwrap_or(1);
            // a NULL partition value of any non-void transform means the source column is NULL in every row
            for (pf, r) in spec.fields.iter().zip(ranges) {
                if pf.source_id == fld.id && pf.transform != Transform::Void && matches!(r, Range::AllNull) {
                    return Some(ColStats { domain: None, nulls: Some(rows), rows });
                }
            }
            if let Some(f) = file {
                let nan_free = f.nan_count(fld.id) == Some(0);
                if let (Some(l), Some(u)) = (f.lower(fld.id), f.upper(fld.id)) {
                    if let (Some(a), Some(b)) = (decode_bound(&fld.ty, l), decode_bound(&fld.ty, u)) {
                        if let Some(d) = value_domain(&fld.ty, &a, &b, nan_free) {
                            return Some(ColStats {
                                domain: Some(d),
                                nulls: f.null_count(fld.id).map(|n| n.max(0) as u64),
                                rows,
                            });
                        }
                    }
                }
                if f.value_count(fld.id).is_some() && f.value_count(fld.id) == f.null_count(fld.id) {
                    return Some(ColStats { domain: None, nulls: Some(rows), rows });
                }
            }
            for (pf, r) in spec.fields.iter().zip(ranges) {
                if pf.source_id != fld.id {
                    continue;
                }
                if let Range::Values(a, b) = r {
                    if let Some(d) = partition_domain(&pf.transform, &fld.ty, a, b) {
                        return Some(ColStats { domain: Some(d), nulls: None, rows });
                    }
                }
            }
            None
        };
        may_match(w, &stats) && self.buckets_may(w, spec, ranges)
    }

    /// Equality and IN predicates against bucketed columns: may a value hash into the range's buckets?
    fn buckets_may(&self, e: &Expr, spec: &PartitionSpec, ranges: &[Range]) -> bool {
        let check = |c: &str, lits: &[Lit]| -> bool {
            let Some(fld) = self.schema.field_by_name(c) else { return true };
            for (pf, r) in spec.fields.iter().zip(ranges) {
                let Transform::Bucket(_) = pf.transform else { continue };
                if pf.source_id != fld.id {
                    continue;
                }
                let ok = match r {
                    Range::Unknown => true,
                    Range::AllNull => false,
                    Range::Values(Datum::Int(lo), Datum::Int(hi)) => lits.iter().any(|l| {
                        match lit_datum(&fld.ty, l).and_then(|d| apply_transform(&pf.transform, &fld.ty, &d)) {
                            Some(Datum::Int(b)) => *lo <= b && b <= *hi,
                            _ => true,
                        }
                    }),
                    Range::Values(..) => true,
                };
                if !ok {
                    return false;
                }
            }
            true
        };
        match e {
            Expr::BinOp { op: BinOpKind::And, left, right } => {
                self.buckets_may(left, spec, ranges) && self.buckets_may(right, spec, ranges)
            }
            Expr::BinOp { op: BinOpKind::Or, left, right } => {
                self.buckets_may(left, spec, ranges) || self.buckets_may(right, spec, ranges)
            }
            Expr::BinOp { op: BinOpKind::Eq, left, right } => {
                if let (Some(c), Some(l)) = (col_of(left), literal(right)) {
                    return check(c, &[l]);
                }
                if let (Some(l), Some(c)) = (literal(left), col_of(right)) {
                    return check(c, &[l]);
                }
                true
            }
            Expr::In { expr, values, negated: false } if !values.is_empty() => {
                let (Some(c), Some(lits)) = (col_of(expr), values.iter().map(literal).collect::<Option<Vec<_>>>())
                else {
                    return true;
                };
                check(c, &lits)
            }
            _ => true,
        }
    }
}

#[cfg(test)]
#[path = "iceberg_tests.rs"]
mod tests;
