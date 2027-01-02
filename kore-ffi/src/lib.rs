//! KORE Layer 24 — C ABI for multi-language bindings.
//!
//! Exposes opaque handles for DataBlock and ML models via a stable C ABI.
//! Compile to:  cdylib → libkore_ffi.so / kore_ffi.dll / libkore_ffi.dylib
//!              staticlib → libkore_ffi.a / kore_ffi.lib
//!
//! Use the generated `include/kore.h` header to call from any C-compatible language.

#![allow(clippy::missing_safety_doc)]

use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_double, c_int, c_longlong};

use kore_core::JoinType;
use kore_core::{Column, ColumnData, DataBlock};
use kore_join::{HashJoin, JoinConfig};
use kore_ml2::{GradientBoostingRegressor, RandomForestClassifier, RandomForestRegressor};
use kore_ml3::{KNearestNeighbors, LinearRegressor, LinearSVM, LogisticRegressor};
extern crate kore_io;
extern crate kore_parquet;

// ─── Error buffer ─────────────────────────────────────────────────────────────

thread_local! {
    static LAST_ERROR: std::cell::RefCell<Option<CString>> = const { std::cell::RefCell::new(None) };
}

fn set_error(msg: impl Into<Vec<u8>>) {
    LAST_ERROR.with(|e| *e.borrow_mut() = Some(CString::new(msg).unwrap_or_default()));
}

/// Returns a pointer to the last error message, or NULL if no error.
/// The pointer is valid until the next KORE call on this thread.
#[no_mangle]
pub extern "C" fn kore_last_error() -> *const c_char {
    LAST_ERROR.with(|e| e.borrow().as_ref().map_or(std::ptr::null(), |s| s.as_ptr()))
}

// ─── DataBlock handle ─────────────────────────────────────────────────────────

pub struct KoreBlock {
    pub inner: DataBlock,
}

/// Create an empty DataBlock.
#[no_mangle]
pub extern "C" fn kore_block_new() -> *mut KoreBlock {
    Box::into_raw(Box::new(KoreBlock { inner: DataBlock { columns: vec![], num_rows: 0 } }))
}

/// Free a DataBlock handle.
#[no_mangle]
pub unsafe extern "C" fn kore_block_free(ptr: *mut KoreBlock) {
    if !ptr.is_null() {
        drop(Box::from_raw(ptr));
    }
}

/// Returns the number of rows in the block.
#[no_mangle]
pub unsafe extern "C" fn kore_block_num_rows(ptr: *const KoreBlock) -> u64 {
    if ptr.is_null() {
        return 0;
    }
    (*ptr).inner.num_rows as u64
}

/// Returns the number of columns in the block.
#[no_mangle]
pub unsafe extern "C" fn kore_block_num_cols(ptr: *const KoreBlock) -> u32 {
    if ptr.is_null() {
        return 0;
    }
    (*ptr).inner.columns.len() as u32
}

/// Add an f64 column to a block.
/// `data` is a pointer to `len` doubles (NaN = null).
#[no_mangle]
pub unsafe extern "C" fn kore_block_add_f64(
    ptr: *mut KoreBlock,
    name: *const c_char,
    data: *const c_double,
    len: u64,
) -> c_int {
    if ptr.is_null() || name.is_null() || data.is_null() {
        return -1;
    }
    let name = match CStr::from_ptr(name).to_str() {
        Ok(s) => s.to_string(),
        Err(_) => return -1,
    };
    let slice = std::slice::from_raw_parts(data, len as usize);
    let vals: Vec<Option<f64>> = slice.iter().map(|&v| if v.is_nan() { None } else { Some(v) }).collect();
    let num_rows = vals.len();
    (*ptr).inner.columns.push(Column { name, data: ColumnData::Float64(vals) });
    (*ptr).inner.num_rows = num_rows;
    0
}

/// Add an i64 column (i64::MIN = null sentinel).
#[no_mangle]
pub unsafe extern "C" fn kore_block_add_i64(
    ptr: *mut KoreBlock,
    name: *const c_char,
    data: *const c_longlong,
    len: u64,
) -> c_int {
    if ptr.is_null() || name.is_null() || data.is_null() {
        return -1;
    }
    let name = match CStr::from_ptr(name).to_str() {
        Ok(s) => s.to_string(),
        Err(_) => return -1,
    };
    let slice = std::slice::from_raw_parts(data, len as usize);
    let vals: Vec<Option<i64>> = slice.iter().map(|&v| if v == i64::MIN { None } else { Some(v) }).collect();
    let num_rows = vals.len();
    (*ptr).inner.columns.push(Column { name, data: ColumnData::Int64(vals) });
    (*ptr).inner.num_rows = num_rows;
    0
}

/// Read f64 column values into a caller-provided buffer.  Returns number of values written.
#[no_mangle]
pub unsafe extern "C" fn kore_block_get_f64(
    ptr: *const KoreBlock,
    col: *const c_char,
    out: *mut c_double,
    maxlen: u64,
) -> i64 {
    if ptr.is_null() || col.is_null() || out.is_null() {
        return -1;
    }
    let col_name = match CStr::from_ptr(col).to_str() {
        Ok(s) => s,
        Err(_) => return -1,
    };
    let block = &(*ptr).inner;
    let column = match block.columns.iter().find(|c| c.name == col_name) {
        Some(c) => c,
        None => {
            set_error(format!("column not found: {col_name}"));
            return -1;
        }
    };
    match &column.data {
        ColumnData::Float64(v) => {
            let n = v.len().min(maxlen as usize);
            let out_slice = std::slice::from_raw_parts_mut(out, n);
            for (i, val) in v[..n].iter().enumerate() {
                out_slice[i] = val.unwrap_or(f64::NAN);
            }
            n as i64
        }
        _ => {
            set_error("column is not f64");
            -1
        }
    }
}

// ─── HashJoin ─────────────────────────────────────────────────────────────────

/// Perform a HashJoin. join_type: 0=inner, 1=left, 2=full.
/// Returns a new KoreBlock (caller owns it — must call kore_block_free).
#[no_mangle]
pub unsafe extern "C" fn kore_hash_join(
    left: *const KoreBlock,
    right: *const KoreBlock,
    left_key: *const c_char,
    right_key: *const c_char,
    join_type: c_int,
) -> *mut KoreBlock {
    if left.is_null() || right.is_null() || left_key.is_null() || right_key.is_null() {
        set_error("null pointer");
        return std::ptr::null_mut();
    }
    let lk = match CStr::from_ptr(left_key).to_str() {
        Ok(s) => s.to_string(),
        Err(_) => {
            set_error("bad lk");
            return std::ptr::null_mut();
        }
    };
    let rk = match CStr::from_ptr(right_key).to_str() {
        Ok(s) => s.to_string(),
        Err(_) => {
            set_error("bad rk");
            return std::ptr::null_mut();
        }
    };
    let jt = match join_type {
        1 => JoinType::Left,
        2 => JoinType::Full,
        _ => JoinType::Inner,
    };
    let cfg = JoinConfig { left_key: lk, right_key: rk, join_type: jt };
    match HashJoin::join(&(*left).inner, &(*right).inner, &cfg) {
        Ok(block) => Box::into_raw(Box::new(KoreBlock { inner: block })),
        Err(e) => {
            set_error(format!("{e}"));
            std::ptr::null_mut()
        }
    }
}

// ─── ML model handle ──────────────────────────────────────────────────────────

pub enum KoreModelInner {
    RfReg(RandomForestRegressor),
    RfClf(RandomForestClassifier),
    GBM(GradientBoostingRegressor),
    LinReg(LinearRegressor),
    Logistic(LogisticRegressor),
    KNN(KNearestNeighbors),
    SVM(LinearSVM),
}

pub struct KoreModel {
    pub inner: KoreModelInner,
}

/// model_type: 0=RF-reg  1=RF-clf  2=GBM  3=LinReg  4=Logistic  5=KNN-reg  6=KNN-clf  7=SVM
#[no_mangle]
pub extern "C" fn kore_model_new(model_type: c_int, param1: c_int, param2: c_int) -> *mut KoreModel {
    let inner = match model_type {
        0 => KoreModelInner::RfReg(RandomForestRegressor::new(param1 as usize, param2 as usize)),
        1 => KoreModelInner::RfClf(RandomForestClassifier::new(param1 as usize, param2 as usize)),
        2 => KoreModelInner::GBM(GradientBoostingRegressor::new(param1 as usize, 0.1, param2 as usize)),
        3 => KoreModelInner::LinReg(LinearRegressor::new(1e-8)),
        4 => KoreModelInner::Logistic(LogisticRegressor::new(0.1, param1 as usize, 32, 1e-4)),
        5 => KoreModelInner::KNN(KNearestNeighbors::new_regressor(param1 as usize)),
        6 => KoreModelInner::KNN(KNearestNeighbors::new_classifier(param1 as usize)),
        7 => KoreModelInner::SVM(LinearSVM::new(0.01, param1 as usize)),
        _ => {
            set_error(format!("unknown model_type {model_type}"));
            return std::ptr::null_mut();
        }
    };
    Box::into_raw(Box::new(KoreModel { inner }))
}

#[no_mangle]
pub unsafe extern "C" fn kore_model_free(ptr: *mut KoreModel) {
    if !ptr.is_null() {
        drop(Box::from_raw(ptr));
    }
}

/// Fit a model.  x_flat is a row-major flat array of n_rows×n_cols doubles.
/// Returns 0 on success, -1 on error.
#[no_mangle]
pub unsafe extern "C" fn kore_model_fit(
    model: *mut KoreModel,
    x_flat: *const c_double,
    n_rows: u64,
    n_cols: u64,
    y: *const c_double,
) -> c_int {
    if model.is_null() || x_flat.is_null() || y.is_null() {
        return -1;
    }
    let nr = n_rows as usize;
    let nc = n_cols as usize;
    let x_raw = std::slice::from_raw_parts(x_flat, nr * nc);
    let y_raw = std::slice::from_raw_parts(y, nr);
    let x: Vec<Vec<f64>> = (0..nr).map(|i| x_raw[i * nc..(i + 1) * nc].to_vec()).collect();
    let y_vec: Vec<f64> = y_raw.to_vec();
    let m = &mut (*model).inner;
    match m {
        KoreModelInner::RfReg(m) => m.fit_raw(&x, &y_vec),
        KoreModelInner::RfClf(m) => m.fit_raw(&x, &y_vec),
        KoreModelInner::GBM(m) => m.fit_raw(&x, &y_vec),
        KoreModelInner::LinReg(m) => m.fit_raw(&x, &y_vec),
        KoreModelInner::Logistic(m) => m.fit_raw(&x, &y_vec),
        KoreModelInner::KNN(m) => m.fit_raw(&x, &y_vec),
        KoreModelInner::SVM(m) => m.fit_raw(&x, &y_vec),
    }
    0
}

/// Predict.  out must have space for n_rows doubles.  Returns 0 on success.
#[no_mangle]
pub unsafe extern "C" fn kore_model_predict(
    model: *const KoreModel,
    x_flat: *const c_double,
    n_rows: u64,
    n_cols: u64,
    out: *mut c_double,
) -> c_int {
    if model.is_null() || x_flat.is_null() || out.is_null() {
        return -1;
    }
    let nr = n_rows as usize;
    let nc = n_cols as usize;
    let x_raw = std::slice::from_raw_parts(x_flat, nr * nc);
    let x: Vec<Vec<f64>> = (0..nr).map(|i| x_raw[i * nc..(i + 1) * nc].to_vec()).collect();
    let preds = match &(*model).inner {
        KoreModelInner::RfReg(m) => m.predict_raw(&x),
        KoreModelInner::RfClf(m) => m.predict_raw(&x),
        KoreModelInner::GBM(m) => m.predict_raw(&x),
        KoreModelInner::LinReg(m) => m.predict_raw(&x),
        KoreModelInner::Logistic(m) => m.predict_raw(&x),
        KoreModelInner::KNN(m) => m.predict_raw(&x),
        KoreModelInner::SVM(m) => m.predict_raw(&x),
    };
    let out_slice = std::slice::from_raw_parts_mut(out, nr);
    out_slice.copy_from_slice(&preds);
    0
}

// ══════════════════════════════════════════════════════════════════════════════
//  SQL SESSION API  —  Universal query interface for all language bindings
//  Same logic as kore-python but exposed through the unified kore_ffi library.
//  All 7 languages (Python, Java, Node.js, Go, C#, R, Ruby) use these calls.
// ══════════════════════════════════════════════════════════════════════════════

use kore_sql::KqlContext;

mod evidence_ffi;
pub use evidence_ffi::{kore_evidence_replay, kore_session_save_evidence};

pub struct KoreSession {
    ctx: KqlContext,
}

/// Create a new SQL session.  Returns an opaque handle; free with kore_session_free.
#[no_mangle]
pub extern "C" fn kore_session_new() -> *mut KoreSession {
    Box::into_raw(Box::new(KoreSession { ctx: KqlContext::new() }))
}

/// Free a session created by kore_session_new.
#[no_mangle]
pub unsafe extern "C" fn kore_session_free(ptr: *mut KoreSession) {
    if !ptr.is_null() {
        drop(Box::from_raw(ptr));
    }
}

/// Load a CSV file as a named table.  Returns 0 on success, -1 on error.
#[no_mangle]
pub unsafe extern "C" fn kore_session_load_csv(
    sess: *mut KoreSession,
    table: *const c_char,
    path: *const c_char,
) -> c_int {
    let s = match (ptr_to_str(table), ptr_to_str(path)) {
        (Some(t), Some(p)) => (t, p),
        _ => {
            set_error("null pointer in kore_session_load_csv");
            return -1;
        }
    };
    if sess.is_null() {
        set_error("null session");
        return -1;
    }
    match load_csv_into(&mut (*sess).ctx, s.0, s.1) {
        Ok(_) => {
            let n = (*sess).ctx.get(s.0).map_or(0, |b| b.num_rows);
            let mut src = kore_sql::evidence::TableSource::new("csv", s.1);
            src.rows_read = n as u64;
            src.files.push(kore_sql::evidence::FileEvidence {
                key: s.1.to_string(),
                size: std::fs::metadata(s.1).map(|m| m.len()).unwrap_or(0),
                rows_read: n as u64,
                rows_out: n as u64,
                ..Default::default()
            });
            (*sess).ctx.set_table_source(s.0, src);
            0
        }
        Err(e) => {
            set_error(e);
            -1
        }
    }
}

/// Load a .kore native binary file as a named table. Returns 0 on success, -1 on error.
/// The .kore format is KORE's own columnar binary format — much faster to load than CSV.
#[no_mangle]
pub unsafe extern "C" fn kore_session_load_kore(
    sess: *mut KoreSession,
    table: *const c_char,
    path: *const c_char,
) -> c_int {
    let s = match (ptr_to_str(table), ptr_to_str(path)) {
        (Some(t), Some(p)) => (t, p),
        _ => {
            set_error("null pointer in kore_session_load_kore");
            return -1;
        }
    };
    if sess.is_null() {
        set_error("null session");
        return -1;
    }
    match kore_io::KoreReader::read_file(std::path::Path::new(s.1)) {
        Ok(block) => {
            evidence_ffi::register_file(&mut (*sess).ctx, s.0, "kore_file", s.1, block, Vec::new());
            0
        }
        Err(e) => {
            set_error(format!("{e}"));
            -1
        }
    }
}

/// Save a registered table to .kore native binary format. Returns 0 on success, -1 on error.
#[no_mangle]
pub unsafe extern "C" fn kore_session_save_kore(
    sess: *const KoreSession,
    table: *const c_char,
    path: *const c_char,
) -> c_int {
    let s = match (ptr_to_str(table), ptr_to_str(path)) {
        (Some(t), Some(p)) => (t, p),
        _ => {
            set_error("null pointer in kore_session_save_kore");
            return -1;
        }
    };
    if sess.is_null() {
        set_error("null session");
        return -1;
    }
    match (*sess).ctx.get(s.0) {
        None => {
            set_error(format!("table not found: {}", s.0));
            -1
        }
        Some(block) => match kore_io::KoreWriter::write_file(std::path::Path::new(s.1), block) {
            Ok(_) => 0,
            Err(e) => {
                set_error(format!("{e}"));
                -1
            }
        },
    }
}

/// Load an Apache Parquet file as a named table. Returns 0 on success, -1 on error.
#[no_mangle]
pub unsafe extern "C" fn kore_session_load_parquet(
    sess: *mut KoreSession,
    table: *const c_char,
    path: *const c_char,
) -> c_int {
    let s = match (ptr_to_str(table), ptr_to_str(path)) {
        (Some(t), Some(p)) => (t, p),
        _ => {
            set_error("null pointer in kore_session_load_parquet");
            return -1;
        }
    };
    if sess.is_null() {
        set_error("null session");
        return -1;
    }
    match kore_parquet::ParquetReader::new(s.1).read() {
        Ok(block) => {
            evidence_ffi::register_file(&mut (*sess).ctx, s.0, "parquet_file", s.1, block, Vec::new());
            if let Ok(cols) = kore_parquet::decimal_columns(s.1) {
                (*sess).ctx.mark_decimal_columns(s.0, &cols);
            }
            0
        }
        Err(e) => {
            set_error(format!("{e}"));
            -1
        }
    }
}

/// Load every `.parquet` object under `url` as one named table
/// (kore-coord `scan_parquet_prefix`, docs/PREFIX_SCAN.md).
/// `url`: `s3://bucket/prefix` (needs the `s3` feature; credentials and region come from the AWS
/// default chain, e.g. `AWS_PROFILE`) or a local directory.
/// `columns`: comma-separated names, or NULL/"" for all. `filter`: a SQL boolean expression, or
/// NULL/"" for none; row groups and objects whose statistics rule it out are not read, and it is
/// applied exactly. `threads <= 0` = default (128). `prune == 0` reads every row group (for comparison).
/// `tail_guess <= 0` = default bytes read from each object's end to get its footer in one request.
/// Returns a JSON report (free with kore_free_string), NULL on error (see kore_last_error()).
/// No local object cache; see kore_session_load_parquet_prefix_cached.
#[no_mangle]
pub unsafe extern "C" fn kore_session_load_parquet_prefix(
    sess: *mut KoreSession,
    table: *const c_char,
    url: *const c_char,
    columns: *const c_char,
    filter: *const c_char,
    threads: c_int,
    prune: c_int,
    tail_guess: i64,
) -> *mut c_char {
    kore_session_load_parquet_prefix_cached(
        sess,
        table,
        url,
        columns,
        filter,
        threads,
        prune,
        tail_guess,
        std::ptr::null(),
    )
}

/// kore_session_load_parquet_prefix plus a local object cache (docs/KEY_INDEX.md, "S3 prefix cache").
/// `cache_dir`: NULL/"" = no cache (the default of the plain function); otherwise objects whose listing
/// has a modified time are kept under `<cache_dir>/<bucket>/` and unchanged ones (same size and
/// modified time) are read from that copy on later loads. Use a temp/cache directory, not a repository.
#[no_mangle]
pub unsafe extern "C" fn kore_session_load_parquet_prefix_cached(
    sess: *mut KoreSession,
    table: *const c_char,
    url: *const c_char,
    columns: *const c_char,
    filter: *const c_char,
    threads: c_int,
    prune: c_int,
    tail_guess: i64,
    cache_dir: *const c_char,
) -> *mut c_char {
    kore_session_load_parquet_prefix_ex(sess, table, url, columns, filter, threads, prune, tail_guess, cache_dir, 0)
}

/// kore_session_load_parquet_prefix_cached plus several prefixes and scan flags (docs/PREFIX_SCAN.md).
/// `url` may hold several URLs, one per line: they are scanned as one table with one work queue
/// (`s3://` URLs must share one bucket; local directories must share one parent).
/// `flags`: bit 0 = add a text column per `name=value` directory (Hive partitions); bit 1 = no probe
/// (do not read the filter's integer columns first). `flags == 0` is what the other two functions use.
#[no_mangle]
pub unsafe extern "C" fn kore_session_load_parquet_prefix_ex(
    sess: *mut KoreSession,
    table: *const c_char,
    url: *const c_char,
    columns: *const c_char,
    filter: *const c_char,
    threads: c_int,
    prune: c_int,
    tail_guess: i64,
    cache_dir: *const c_char,
    flags: c_int,
) -> *mut c_char {
    let (t, u) = match (ptr_to_str(table), ptr_to_str(url)) {
        (Some(t), Some(u)) => (t, u),
        _ => {
            set_error("null pointer in kore_session_load_parquet_prefix_ex");
            return std::ptr::null_mut();
        }
    };
    if sess.is_null() {
        set_error("null session");
        return std::ptr::null_mut();
    }
    let cols: Option<Vec<String>> = ptr_to_str(columns)
        .map(|c| c.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect::<Vec<_>>())
        .filter(|v| !v.is_empty());
    let args = evidence_ffi::PrefixArgs {
        url: u,
        columns: cols,
        filter: ptr_to_str(filter).map(str::to_string).filter(|f| !f.trim().is_empty()),
        threads: if threads > 0 { threads as usize } else { kore_coord::scan::PrefixScan::default().threads },
        prune: prune != 0,
        tail_guess: if tail_guess > 0 { tail_guess as u64 } else { kore_coord::scan::PrefixScan::default().tail_guess },
        cache_dir: ptr_to_str(cache_dir),
        flags,
    };
    match evidence_ffi::load_prefix(&mut (*sess).ctx, t, &args) {
        Ok(r) => {
            let json = serde_json::json!({
                "objects": r.objects, "objects_bytes": r.objects_bytes, "objects_skipped": r.objects_skipped,
                "row_groups": r.row_groups, "row_groups_read": r.row_groups_read,
                "rows_read": r.rows_read, "rows_out": r.rows_out,
                "bytes_fetched": r.bytes_fetched, "requests": r.requests,
                "objects_probe_skipped": r.objects_probe_skipped, "prefixes": r.prefixes,
                "list_ms": r.list_ms, "scan_ms": r.scan_ms,
                "cache_hits": r.cache_hits, "cache_writes": r.cache_writes,
            })
            .to_string();
            CString::new(json).map(|cs| cs.into_raw()).unwrap_or(std::ptr::null_mut())
        }
        Err(e) => {
            set_error(e);
            std::ptr::null_mut()
        }
    }
}

/// Load a snapshot of an Apache Iceberg table (format v1/v2, Parquet data files) as a named table
/// (kore-coord `iceberg`, docs/ICEBERG.md). Position deletes are applied; equality deletes are refused.
/// `location`: a `*.metadata.json` (`s3://bucket/..` with the `s3` feature, or a local path), or the
/// table directory (its newest metadata file is read; e.g. the location a catalog reports).
/// `snapshot_id != 0` reads that snapshot; else `as_of_ms > 0` reads the snapshot current at that time
/// (ms since epoch); else the current snapshot.
/// `columns` / `filter` / `threads` / `prune` as for kore_session_load_parquet_prefix: a filter also skips
/// manifests and data files by partition values (identity, bucket, year/month/day/hour, truncate) and
/// column bounds. `flags`: bit 1 = no probe. Returns a JSON report (free with kore_free_string), NULL on error.
#[no_mangle]
pub unsafe extern "C" fn kore_session_load_iceberg(
    sess: *mut KoreSession,
    table: *const c_char,
    location: *const c_char,
    snapshot_id: i64,
    as_of_ms: i64,
    columns: *const c_char,
    filter: *const c_char,
    threads: c_int,
    prune: c_int,
    flags: c_int,
) -> *mut c_char {
    let (t, loc) = match (ptr_to_str(table), ptr_to_str(location)) {
        (Some(t), Some(l)) => (t, l.trim()),
        _ => {
            set_error("null pointer in kore_session_load_iceberg");
            return std::ptr::null_mut();
        }
    };
    if sess.is_null() {
        set_error("null session");
        return std::ptr::null_mut();
    }
    let args = evidence_ffi::IcebergArgs {
        location: loc,
        snapshot_id,
        as_of_ms,
        columns: ptr_to_str(columns)
            .map(|c| c.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect::<Vec<_>>())
            .filter(|v| !v.is_empty()),
        filter: ptr_to_str(filter).map(str::to_string).filter(|f| !f.trim().is_empty()),
        threads: if threads > 0 { threads as usize } else { kore_coord::iceberg::IcebergScan::default().threads },
        prune: prune != 0,
        flags,
    };
    match evidence_ffi::load_iceberg(&mut (*sess).ctx, t, &args) {
        Ok((meta_key, r)) => {
            let s = &r.scan;
            let json = serde_json::json!({
                "metadata": meta_key, "snapshot_id": r.snapshot_id, "schema_id": r.schema_id,
                "manifests": r.manifests, "manifests_skipped": r.manifests_skipped,
                "data_files": r.data_files, "data_files_skipped": r.data_files_skipped,
                "delete_files_read": r.delete_files_read, "deleted_positions": r.deleted_positions,
                "row_groups": s.row_groups, "row_groups_read": s.row_groups_read, "rows_read": s.rows_read, "rows_out": s.rows_out,
                "objects_skipped": s.objects_skipped, "objects_probe_skipped": s.objects_probe_skipped,
                "bytes_fetched": s.bytes_fetched, "requests": s.requests,
                "plan_ms": r.plan_ms, "deletes_ms": r.deletes_ms, "scan_ms": s.scan_ms,
            }).to_string();
            CString::new(json).map(|cs| cs.into_raw()).unwrap_or(std::ptr::null_mut())
        }
        Err(e) => {
            set_error(e.to_string());
            std::ptr::null_mut()
        }
    }
}

type KeyOf = Box<dyn Fn(&str) -> Result<String, kore_core::KoreError> + Sync>;

/// The store, the key of `location` in it, and the function turning paths written in the table's
/// metadata (`s3://`, `s3a://`, `file:` URIs, local paths) into keys of that store.
fn iceberg_store(
    location: &str,
) -> Result<(std::sync::Arc<dyn kore_object_store::ObjectStore>, String, KeyOf, String), String> {
    let bad = |p: &str, why: &str| kore_core::KoreError::InvalidArgument(format!("{p}: {why}"));
    for scheme in ["s3://", "s3a://", "s3n://"] {
        let Some(rest) = location.strip_prefix(scheme) else { continue };
        let (bucket, key) = rest.split_once('/').unwrap_or((rest, ""));
        if bucket.is_empty() {
            return Err(format!("no bucket in {location}"));
        }
        let (store, _) = prefix_store(&format!("s3://{bucket}/"))?;
        let b = bucket.to_string();
        let key_of: KeyOf = Box::new(move |p: &str| {
            ["s3://", "s3a://", "s3n://"]
                .iter()
                .find_map(|s| p.strip_prefix(s))
                .and_then(|r| r.strip_prefix(&format!("{b}/")))
                .map(str::to_string)
                .ok_or_else(|| bad(p, &format!("not an object of bucket {b}")))
        });
        return Ok((store, key.trim_end_matches('/').to_string(), key_of, format!("s3://{bucket}")));
    }
    // local: one store rooted at the filesystem root, keys are paths below it
    let local = |p: &str| -> String {
        let p = p.strip_prefix("file://").or_else(|| p.strip_prefix("file:")).unwrap_or(p);
        // `/C:/x` (a Windows path written as a URI path)
        let b = p.as_bytes();
        let p = if b.len() > 2 && b[0] == b'/' && b[2] == b':' { &p[1..] } else { p };
        p.replace('\\', "/")
    };
    let path = local(location);
    let root: String = match path.as_bytes() {
        [d, b':', ..] if d.is_ascii_alphabetic() => format!("{}:/", *d as char),
        [b'/', ..] => "/".into(),
        _ => return Err(format!("a local Iceberg location must be an absolute path: {location}")),
    };
    let store: std::sync::Arc<dyn kore_object_store::ObjectStore> =
        std::sync::Arc::new(kore_object_store::LocalStore::new(&root));
    let r2 = root.clone();
    let key_of: KeyOf = Box::new(move |p: &str| {
        let q = local(p);
        if q.len() >= r2.len() && q[..r2.len()].eq_ignore_ascii_case(&r2) {
            Ok(q[r2.len()..].to_string())
        } else {
            Err(bad(p, &format!("not under {r2}")))
        }
    });
    let key = key_of(&path).map_err(|e| e.to_string())?;
    Ok((store, key.trim_end_matches('/').to_string(), key_of, root))
}

/// Cache sub-directory of a prefix URL: the bucket name (only `[A-Za-z0-9._-]` kept), or `local`.
fn cache_subdir(url: &str) -> String {
    let b: String = url
        .strip_prefix("s3://")
        .and_then(|r| r.split('/').next())
        .unwrap_or("")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .collect();
    if b.is_empty() || b.chars().all(|c| c == '.') {
        "local".into()
    } else {
        b
    }
}

/// Build a key-to-file index (kore-coord `fileindex`, docs/FILE_INDEX.md): read only the integer column
/// `key_col` of every `.parquet` object under `url` (one URL per line, as for
/// kore_session_load_parquet_prefix) and write which objects / row groups hold each key to `index_path`.
/// `threads <= 0` = 128. Returns a JSON report (free with kore_free_string), NULL on error.
#[no_mangle]
pub unsafe extern "C" fn kore_build_file_index(
    url: *const c_char,
    key_col: *const c_char,
    index_path: *const c_char,
    threads: c_int,
) -> *mut c_char {
    let (u, k, p) = match (ptr_to_str(url), ptr_to_str(key_col), ptr_to_str(index_path)) {
        (Some(u), Some(k), Some(p)) => (u, k, p),
        _ => {
            set_error("null pointer in kore_build_file_index");
            return std::ptr::null_mut();
        }
    };
    let urls: Vec<&str> = u.lines().map(str::trim).filter(|x| !x.is_empty()).collect();
    let (store, prefixes) = match prefix_stores(&urls) {
        Ok(x) => x,
        Err(e) => {
            set_error(e);
            return std::ptr::null_mut();
        }
    };
    let threads = if threads > 0 { threads as usize } else { 128 };
    match kore_coord::fileindex::build_file_index(
        store,
        &prefixes,
        k,
        threads,
        kore_coord::scan::PrefixScan::default().tail_guess,
    ) {
        Ok((mut idx, r)) => {
            idx.source = source_of(&urls);
            if let Err(e) = idx.save(std::path::Path::new(p)) {
                set_error(format!("{e}"));
                return std::ptr::null_mut();
            }
            let json = serde_json::json!({
                "objects": r.objects, "postings": r.postings, "distinct_keys": r.distinct_keys, "rows_read": r.rows_read,
                "bytes_fetched": r.bytes_fetched, "requests": r.requests, "retried": r.retried, "list_ms": r.list_ms, "build_ms": r.build_ms,
            }).to_string();
            CString::new(json).map(|cs| cs.into_raw()).unwrap_or(std::ptr::null_mut())
        }
        Err(e) => {
            set_error(format!("{e}"));
            std::ptr::null_mut()
        }
    }
}

/// The store root the prefixes of `urls` are relative to: `s3://bucket`, or the shared parent directory.
fn source_of(urls: &[&str]) -> String {
    match urls.first() {
        Some(u) if u.starts_with("s3://") => format!("s3://{}", u[5..].split('/').next().unwrap_or("")),
        Some(u) if urls.len() == 1 => u.to_string(),
        Some(u) => std::path::Path::new(u.trim_end_matches(['/', '\\']))
            .parent()
            .map(|p| p.display().to_string())
            .unwrap_or_default(),
        None => String::new(),
    }
}

/// Load the rows whose key (the index's key column) is one of `keys[0..nkeys]`, reading only the objects and
/// row groups the index at `index_path` points at. `verify != 0`: list the prefixes again and also scan objects
/// that are new or changed since the index was built (exact result); `verify == 0` trusts the index.
/// `columns`, `filter`, `threads`, `flags` as for kore_session_load_parquet_prefix. Returns a JSON report.
#[no_mangle]
pub unsafe extern "C" fn kore_session_load_with_file_index(
    sess: *mut KoreSession,
    table: *const c_char,
    index_path: *const c_char,
    keys: *const i64,
    nkeys: usize,
    columns: *const c_char,
    filter: *const c_char,
    threads: c_int,
    verify: c_int,
    flags: c_int,
) -> *mut c_char {
    if sess.is_null() {
        set_error("null session");
        return std::ptr::null_mut();
    }
    let (t, p) = match (ptr_to_str(table), ptr_to_str(index_path)) {
        (Some(t), Some(p)) => (t, p),
        _ => {
            set_error("null pointer in kore_session_load_with_file_index");
            return std::ptr::null_mut();
        }
    };
    if keys.is_null() && nkeys > 0 {
        set_error("null keys");
        return std::ptr::null_mut();
    }
    let ks: &[i64] = if nkeys == 0 { &[] } else { std::slice::from_raw_parts(keys, nkeys) };
    let idx = match kore_coord::fileindex::FileIndex::load(std::path::Path::new(p)) {
        Ok(i) => i,
        Err(e) => {
            set_error(format!("{e}"));
            return std::ptr::null_mut();
        }
    };
    let (store, _) = match prefix_store(&idx.source) {
        Ok(x) => x,
        Err(e) => {
            set_error(e);
            return std::ptr::null_mut();
        }
    };
    let opts = kore_coord::scan::PrefixScan {
        columns: ptr_to_str(columns)
            .map(|c| c.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect::<Vec<_>>())
            .filter(|v| !v.is_empty()),
        filter: ptr_to_str(filter).map(str::to_string).filter(|f| !f.trim().is_empty()),
        threads: if threads > 0 { threads as usize } else { kore_coord::scan::PrefixScan::default().threads },
        hive_partitions: flags & 1 != 0,
        probe: flags & 2 == 0,
        ..Default::default()
    };
    match kore_coord::fileindex::scan_with_file_index(store, &idx, ks, &opts, verify != 0) {
        Ok((block, r)) => {
            (*sess).ctx.register(t, block);
            let s = &r.scan;
            let json = serde_json::json!({
                "objects_from_index": r.objects_from_index, "objects_changed": r.objects_changed,
                "objects_gone": r.objects_gone, "verified": r.verified,
                "objects": s.objects, "objects_skipped": s.objects_skipped, "rows_read": s.rows_read, "rows_out": s.rows_out,
                "bytes_fetched": s.bytes_fetched, "requests": s.requests, "list_ms": s.list_ms, "scan_ms": s.scan_ms,
            }).to_string();
            CString::new(json).map(|cs| cs.into_raw()).unwrap_or(std::ptr::null_mut())
        }
        Err(e) => {
            set_error(format!("{e}"));
            std::ptr::null_mut()
        }
    }
}

/// One store and the key prefixes for several URLs (one per line): every `s3://` URL must name the same
/// bucket; local directories must share one parent directory.
fn prefix_stores(urls: &[&str]) -> Result<(std::sync::Arc<dyn kore_object_store::ObjectStore>, Vec<String>), String> {
    match urls {
        [] => Err("no URL given".into()),
        [one] => prefix_store(one).map(|(s, p)| (s, vec![p])),
        _ if urls.iter().all(|u| u.starts_with("s3://")) => {
            let bucket = |u: &str| u[5..].split('/').next().unwrap_or("").to_string();
            let b0 = bucket(urls[0]);
            if let Some(u) = urls.iter().find(|u| bucket(u) != b0) {
                return Err(format!("all URLs must use bucket {b0}: {u}"));
            }
            let (store, _) = prefix_store(urls[0])?;
            Ok((store, urls.iter().map(|u| u[5 + b0.len()..].trim_start_matches('/').to_string()).collect()))
        }
        _ if urls.iter().all(|u| !u.starts_with("s3://")) => {
            let paths: Vec<std::path::PathBuf> =
                urls.iter().map(|u| std::path::PathBuf::from(u.trim_end_matches(['/', '\\']))).collect();
            let parent = paths[0].parent().ok_or("a local directory needs a parent")?.to_path_buf();
            let mut names = Vec::new();
            for p in &paths {
                if !p.is_dir() {
                    return Err(format!("not a directory: {}", p.display()));
                }
                if p.parent() != Some(parent.as_path()) {
                    return Err(format!("local directories must share one parent: {}", p.display()));
                }
                names.push(p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default());
            }
            Ok((std::sync::Arc::new(kore_object_store::LocalStore::new(parent)), names))
        }
        _ => Err("mix of s3:// and local URLs".into()),
    }
}

/// The store and key prefix for a `kore_session_load_parquet_prefix` URL.
fn prefix_store(url: &str) -> Result<(std::sync::Arc<dyn kore_object_store::ObjectStore>, String), String> {
    if let Some(rest) = url.strip_prefix("s3://") {
        let (bucket, prefix) = rest.split_once('/').unwrap_or((rest, ""));
        if bucket.is_empty() {
            return Err(format!("no bucket in {url}"));
        }
        #[cfg(feature = "s3")]
        {
            let store = kore_object_store::S3Store::connect("https://s3.amazonaws.com", bucket, "us-east-1");
            return Ok((std::sync::Arc::new(store), prefix.to_string()));
        }
        #[cfg(not(feature = "s3"))]
        {
            let _ = prefix;
            return Err("kore_ffi was built without the `s3` feature; rebuild with --features s3".into());
        }
    }
    let p = std::path::Path::new(url);
    if !p.is_dir() {
        return Err(format!("not a directory: {url}"));
    }
    Ok((std::sync::Arc::new(kore_object_store::LocalStore::new(p)), String::new()))
}

/// Register a DataBlock as a named table inside a session.
/// The session takes a COPY of the block data.
#[no_mangle]
pub unsafe extern "C" fn kore_session_register_block(
    sess: *mut KoreSession,
    table: *const c_char,
    block: *const KoreBlock,
) -> c_int {
    if sess.is_null() || block.is_null() {
        return -1;
    }
    let name = match ptr_to_str(table) {
        Some(s) => s,
        None => return -1,
    };
    (*sess).ctx.register(name, (*block).inner.clone());
    0
}

/// Execute a SQL query and return the result as a JSON UTF-8 string.
/// The caller MUST free the returned string with kore_free_string.
/// Returns NULL on error (check kore_last_error()).
#[no_mangle]
pub unsafe extern "C" fn kore_session_query(sess: *mut KoreSession, sql: *const c_char) -> *mut c_char {
    if sess.is_null() {
        set_error("null session");
        return std::ptr::null_mut();
    }
    let sql_str = match ptr_to_str(sql) {
        Some(s) => s,
        None => {
            set_error("null sql");
            return std::ptr::null_mut();
        }
    };
    match kore_sql::query(sql_str, &(*sess).ctx) {
        Ok(block) => {
            let json = block_to_json_stripped(&block);
            drop(block);
            // moves the buffer into the CString (no second copy); fails only on an interior NUL, which
            // serde_json never emits (it escapes control characters)
            CString::new(json).map(|cs| cs.into_raw()).unwrap_or(std::ptr::null_mut())
        }
        Err(e) => {
            set_error(format!("{e}"));
            std::ptr::null_mut()
        }
    }
}

/// Load a CSV file with the kore-io `CsvReader` (RFC 4180: quoted commas, quoted line breaks, `""`
/// escapes; empty value = NULL; Bool / Int64 / Float64 / text inference over the whole column).
/// `strict != 0`: a row with the wrong number of fields is an error naming the row.
/// Otherwise short rows are padded with NULL and extra fields dropped.
/// Returns the number of malformed rows (>= 0) on success, -1 on error (see kore_last_error()).
/// Added next to kore_session_load_csv, which keeps its own line-based loader unchanged.
#[no_mangle]
pub unsafe extern "C" fn kore_session_load_csv_rfc(
    sess: *mut KoreSession,
    table: *const c_char,
    path: *const c_char,
    strict: c_int,
) -> i64 {
    let s = match (ptr_to_str(table), ptr_to_str(path)) {
        (Some(t), Some(p)) => (t, p),
        _ => {
            set_error("null pointer in kore_session_load_csv_rfc");
            return -1;
        }
    };
    if sess.is_null() {
        set_error("null session");
        return -1;
    }
    match kore_io::CsvReader::new(s.1).strict(strict != 0).read_with_report() {
        Ok((block, report)) => {
            evidence_ffi::register_file(
                &mut (*sess).ctx,
                s.0,
                "csv_rfc",
                s.1,
                block,
                vec![("strict".into(), if strict != 0 { "1" } else { "0" }.into())],
            );
            report.malformed_rows as i64
        }
        Err(e) => {
            set_error(format!("{e}"));
            -1
        }
    }
}

/// Execute a SQL query and return the result as column-major JSON (UTF-8):
/// `{"names":[...],"types":[...],"num_rows":N,"columns":[[col 0 values],[col 1 values],...]}`.
/// Column order and names are the engine's (no sorting, no name stripping). Types are
/// `"int64" | "float64" | "bool" | "str"`. Every row is written (no limit); ints are JSON integers;
/// finite floats use the shortest round-trip form (full precision); NaN / +-inf are written as the
/// tokens `NaN`, `Infinity`, `-Infinity` (accepted by Python's `json`); NULL is `null`.
/// The caller MUST free the returned string with kore_free_string. Returns NULL on error.
#[no_mangle]
pub unsafe extern "C" fn kore_session_query_columns(sess: *mut KoreSession, sql: *const c_char) -> *mut c_char {
    if sess.is_null() {
        set_error("null session");
        return std::ptr::null_mut();
    }
    let sql_str = match ptr_to_str(sql) {
        Some(s) => s,
        None => {
            set_error("null sql");
            return std::ptr::null_mut();
        }
    };
    match kore_sql::query(sql_str, &(*sess).ctx) {
        Ok(block) => {
            let json = block_to_columns_json(&block);
            drop(block);
            match CString::new(json) {
                Ok(cs) => cs.into_raw(),
                Err(_) => {
                    set_error("result contains a NUL byte");
                    std::ptr::null_mut()
                }
            }
        }
        Err(e) => {
            set_error(format!("{e}"));
            std::ptr::null_mut()
        }
    }
}

/// Rows of `table` whose BIGINT column `key_col` equals one of `keys[0..nkeys]`, without SQL
/// (`KqlContext::lookup`, key index; docs/KEY_INDEX.md). `columns`: comma-separated names, or NULL/""
/// for all. Returns the same column-major JSON as kore_session_query_columns (free with
/// kore_free_string), NULL on error (see kore_last_error()).
#[no_mangle]
pub unsafe extern "C" fn kore_session_lookup(
    sess: *mut KoreSession,
    table: *const c_char,
    key_col: *const c_char,
    keys: *const i64,
    nkeys: usize,
    columns: *const c_char,
) -> *mut c_char {
    if sess.is_null() {
        set_error("null session");
        return std::ptr::null_mut();
    }
    let (t, k) = match (ptr_to_str(table), ptr_to_str(key_col)) {
        (Some(t), Some(k)) => (t, k),
        _ => {
            set_error("null pointer in kore_session_lookup");
            return std::ptr::null_mut();
        }
    };
    if keys.is_null() && nkeys > 0 {
        set_error("null keys");
        return std::ptr::null_mut();
    }
    let ks: &[i64] = if nkeys == 0 { &[] } else { std::slice::from_raw_parts(keys, nkeys) };
    let cols: Option<Vec<&str>> = ptr_to_str(columns)
        .map(|c| c.split(',').map(str::trim).filter(|s| !s.is_empty()).collect::<Vec<_>>())
        .filter(|v| !v.is_empty());
    match (*sess).ctx.lookup(t, k, ks, cols.as_deref()) {
        Ok(block) => match CString::new(block_to_columns_json(&block)) {
            Ok(cs) => cs.into_raw(),
            Err(_) => {
                set_error("result contains a NUL byte");
                std::ptr::null_mut()
            }
        },
        Err(e) => {
            set_error(format!("{e}"));
            std::ptr::null_mut()
        }
    }
}

/// kore_session_lookup for a text key column (`KqlContext::lookup_text`): `keys[0..nkeys]` are UTF-8
/// C strings; a NULL entry matches no row (as `IN (.., NULL)` in SQL). Same JSON result and errors.
#[no_mangle]
pub unsafe extern "C" fn kore_session_lookup_text(
    sess: *mut KoreSession,
    table: *const c_char,
    key_col: *const c_char,
    keys: *const *const c_char,
    nkeys: usize,
    columns: *const c_char,
) -> *mut c_char {
    if sess.is_null() {
        set_error("null session");
        return std::ptr::null_mut();
    }
    let (t, k) = match (ptr_to_str(table), ptr_to_str(key_col)) {
        (Some(t), Some(k)) => (t, k),
        _ => {
            set_error("null pointer in kore_session_lookup_text");
            return std::ptr::null_mut();
        }
    };
    if keys.is_null() && nkeys > 0 {
        set_error("null keys");
        return std::ptr::null_mut();
    }
    let raw: &[*const c_char] = if nkeys == 0 { &[] } else { std::slice::from_raw_parts(keys, nkeys) };
    let mut ks: Vec<&str> = Vec::with_capacity(raw.len());
    for &p in raw {
        if p.is_null() {
            continue;
        }
        match CStr::from_ptr(p).to_str() {
            Ok(s) => ks.push(s),
            Err(_) => {
                set_error("lookup key is not valid UTF-8");
                return std::ptr::null_mut();
            }
        }
    }
    let cols: Option<Vec<&str>> = ptr_to_str(columns)
        .map(|c| c.split(',').map(str::trim).filter(|s| !s.is_empty()).collect::<Vec<_>>())
        .filter(|v| !v.is_empty());
    match (*sess).ctx.lookup_text(t, k, &ks, cols.as_deref()) {
        Ok(block) => match CString::new(block_to_columns_json(&block)) {
            Ok(cs) => cs.into_raw(),
            Err(_) => {
                set_error("result contains a NUL byte");
                std::ptr::null_mut()
            }
        },
        Err(e) => {
            set_error(format!("{e}"));
            std::ptr::null_mut()
        }
    }
}

/// Execute a SQL query and return only its row count (no result serialisation), or -1 on error.
/// Lets a caller time the engine separately from result marshalling.
#[no_mangle]
pub unsafe extern "C" fn kore_session_query_num_rows(sess: *mut KoreSession, sql: *const c_char) -> i64 {
    if sess.is_null() {
        set_error("null session");
        return -1;
    }
    let sql_str = match ptr_to_str(sql) {
        Some(s) => s,
        None => {
            set_error("null sql");
            return -1;
        }
    };
    match kore_sql::query(sql_str, &(*sess).ctx) {
        Ok(block) => block.num_rows as i64,
        Err(e) => {
            set_error(format!("{e}"));
            -1
        }
    }
}

fn block_to_columns_json(block: &DataBlock) -> Vec<u8> {
    let n = block.num_rows;
    let mut out: Vec<u8> = Vec::with_capacity(64 + n * 12 * block.columns.len().max(1));
    out.extend_from_slice(b"{\"names\":[");
    for (i, c) in block.columns.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        write_json_str(&mut out, &c.name);
    }
    out.extend_from_slice(b"],\"types\":[");
    for (i, c) in block.columns.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        out.extend_from_slice(match &c.data {
            ColumnData::Int64(_) => b"\"int64\"" as &[u8],
            ColumnData::Float64(_) => b"\"float64\"",
            ColumnData::Bool(_) => b"\"bool\"",
            ColumnData::Str(_) | ColumnData::StrDict { .. } => b"\"str\"",
        });
    }
    out.extend_from_slice(b"],\"num_rows\":");
    out.extend_from_slice(n.to_string().as_bytes());
    out.extend_from_slice(b",\"columns\":[");
    for (i, c) in block.columns.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        out.push(b'[');
        for r in 0..n {
            if r > 0 {
                out.push(b',');
            }
            match &c.data {
                ColumnData::Float64(v) => match v.get(r) {
                    Some(Some(f)) if f.is_finite() => {
                        let _ = serde_json::to_writer(&mut out, f);
                    }
                    Some(Some(f)) if f.is_nan() => out.extend_from_slice(b"NaN"),
                    Some(Some(f)) if *f > 0.0 => out.extend_from_slice(b"Infinity"),
                    Some(Some(_)) => out.extend_from_slice(b"-Infinity"),
                    _ => out.extend_from_slice(b"null"),
                },
                other => write_cell(&mut out, other, r),
            }
        }
        out.push(b']');
    }
    out.extend_from_slice(b"]}");
    out
}

/// Return the row count of a registered table, or -1 if not found.
#[no_mangle]
pub unsafe extern "C" fn kore_session_row_count(sess: *const KoreSession, table: *const c_char) -> i64 {
    if sess.is_null() {
        return -1;
    }
    let name = match ptr_to_str(table) {
        Some(s) => s,
        None => return -1,
    };
    (*sess).ctx.get(name).map(|b| b.num_rows as i64).unwrap_or(-1)
}

// ── Proven data laws (kore-sql/src/laws/, docs/LAWS.md) ──────────────────────

/// Verify brain rule codes (one per line) on every row of `table` and keep those that hold exactly.
/// Returns JSON `{"table", "rows", "content_hash", "verify_ms", "accepted": [code], "rejected": [[code,
/// violating_rows, first_row]], "unsupported": [[code, reason]]}`; free with kore_free_string.
/// NULL on error (see kore_last_error()).
#[no_mangle]
pub unsafe extern "C" fn kore_session_register_laws(
    sess: *mut KoreSession,
    table: *const c_char,
    codes: *const c_char,
) -> *mut c_char {
    if sess.is_null() {
        set_error("null session");
        return std::ptr::null_mut();
    }
    let (t, c) = match (ptr_to_str(table), ptr_to_str(codes)) {
        (Some(t), Some(c)) => (t, c),
        _ => {
            set_error("null pointer in kore_session_register_laws");
            return std::ptr::null_mut();
        }
    };
    let list: Vec<&str> = c.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    match (*sess).ctx.register_law_codes(t, &list) {
        Ok(r) => {
            let v = serde_json::json!({
                "table": r.table, "rows": r.rows, "content_hash": format!("{:016x}", r.content_hash),
                "verify_ms": r.verify_ms, "accepted": r.accepted,
                "rejected": r.rejected.iter().map(|(c, n, f)| serde_json::json!([c, n, f])).collect::<Vec<_>>(),
                "unsupported": r.unsupported.iter().map(|(c, w)| serde_json::json!([c, w])).collect::<Vec<_>>(),
            });
            CString::new(v.to_string()).map(|cs| cs.into_raw()).unwrap_or(std::ptr::null_mut())
        }
        Err(e) => {
            set_error(format!("{e}"));
            std::ptr::null_mut()
        }
    }
}

/// The laws the last query on this thread used, as a JSON list of audit lines; free with kore_free_string.
#[no_mangle]
pub unsafe extern "C" fn kore_session_laws_used(sess: *const KoreSession) -> *mut c_char {
    if sess.is_null() {
        set_error("null session");
        return std::ptr::null_mut();
    }
    let v = serde_json::Value::from((*sess).ctx.last_laws_used());
    CString::new(v.to_string()).map(|cs| cs.into_raw()).unwrap_or(std::ptr::null_mut())
}

/// Turn the use of laws on (`on != 0`, the default) or off. Returns 0, or -1 for a null session.
#[no_mangle]
pub unsafe extern "C" fn kore_session_set_laws_enabled(sess: *mut KoreSession, on: c_int) -> c_int {
    if sess.is_null() {
        return -1;
    }
    (*sess).ctx.set_laws_enabled(on != 0);
    0
}

/// Double-quote reading for this session (docs/DQUOTE_IDENT.md): `on == 0` (default) reads `"abc"` as a quoted
/// identifier (standard SQL); `on != 0` reads it as a string literal (Spark). Same as `SET dquote = 'string'`.
/// Returns 0, or -1 for a null session.
#[no_mangle]
pub unsafe extern "C" fn kore_session_set_dquote_strings(sess: *mut KoreSession, on: c_int) -> c_int {
    if sess.is_null() {
        return -1;
    }
    (*sess).ctx.set_dquote_strings(on != 0);
    0
}

/// Free a string returned by kore_session_query.
#[no_mangle]
pub unsafe extern "C" fn kore_free_string(s: *mut c_char) {
    if !s.is_null() {
        drop(CString::from_raw(s));
    }
}

// ── Internal helpers ──────────────────────────────────────────────────────────

unsafe fn ptr_to_str<'a>(p: *const c_char) -> Option<&'a str> {
    if p.is_null() {
        return None;
    }
    CStr::from_ptr(p).to_str().ok()
}

/// Split one CSV record. Fields may be double-quoted (commas inside, `""` for a quote); unquoted
/// fields are trimmed. Records do not span lines.
fn split_csv<'a>(line: &'a str, out: &mut Vec<std::borrow::Cow<'a, str>>) {
    use std::borrow::Cow;
    out.clear();
    let b = line.as_bytes();
    let mut i = 0;
    loop {
        if i < b.len() && b[i] == b'"' {
            let mut j = i + 1;
            let mut escaped = false;
            loop {
                match b[j.min(b.len())..].iter().position(|&c| c == b'"') {
                    None => {
                        j = b.len();
                        break;
                    }
                    Some(p) => {
                        j += p;
                        if j + 1 < b.len() && b[j + 1] == b'"' {
                            escaped = true;
                            j += 2;
                            continue;
                        }
                        break;
                    }
                }
            }
            let inner = &line[i + 1..j.min(b.len())];
            out.push(if escaped { Cow::Owned(inner.replace("\"\"", "\"")) } else { Cow::Borrowed(inner) });
            let mut k = (j + 1).min(b.len());
            while k < b.len() && b[k] != b',' {
                k += 1;
            }
            i = k;
        } else {
            let end = b[i.min(b.len())..].iter().position(|&c| c == b',').map_or(b.len(), |p| i + p);
            out.push(Cow::Borrowed(line[i.min(b.len())..end].trim()));
            i = end;
        }
        if i >= b.len() {
            break;
        }
        i += 1;
        if i == b.len() {
            out.push(Cow::Borrowed(""));
            break;
        }
    }
}

fn load_csv_into(ctx: &mut KqlContext, table_name: &str, path: &str) -> Result<(), String> {
    use std::collections::HashMap;
    use std::io::{BufRead, BufReader};

    // ── Pass 1: read header + 2 000 sample rows → determine column types ──────
    let file1 = std::fs::File::open(path).map_err(|e| format!("open {path}: {e}"))?;
    let mut r1 = BufReader::new(file1);

    let mut hdr = String::new();
    r1.read_line(&mut hdr).map_err(|e| e.to_string())?;
    // A header cell `name::str` declares a text column (no numeric inference: zip codes, ids with leading zeros).
    let mut force_str: Vec<bool> = Vec::new();
    let headers: Vec<String> = {
        let mut f = Vec::new();
        split_csv(hdr.trim_end(), &mut f);
        f.iter()
            .map(|h| match h.strip_suffix("::str") {
                Some(n) => {
                    force_str.push(true);
                    n.to_string()
                }
                None => {
                    force_str.push(false);
                    h.to_string()
                }
            })
            .collect()
    };
    let nc = headers.len();

    const SAMPLE: usize = 2_000;
    // For each column: track if all non-empty values parse as i64, f64, and cardinality.
    let mut all_i64: Vec<bool> = vec![true; nc];
    let mut all_f64: Vec<bool> = vec![true; nc];
    let mut seen: Vec<std::collections::HashSet<u64>> = (0..nc).map(|_| Default::default()).collect();
    let mut seen_many: Vec<bool> = vec![false; nc]; // >255 unique
    let mut any_val: Vec<bool> = vec![false; nc];
    let mut nsampled = 0usize;

    let hdr_bytes = hdr.len();
    let mut sample_bytes = 0usize;
    let mut sample_eof = false;
    let mut line = String::new();
    while nsampled < SAMPLE {
        line.clear();
        if r1.read_line(&mut line).map_err(|e| e.to_string())? == 0 {
            sample_eof = true;
            break;
        }
        sample_bytes += line.len();
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            continue;
        }
        let mut vals = Vec::with_capacity(nc);
        split_csv(trimmed, &mut vals);
        for i in 0..nc {
            let v: &str = vals.get(i).map(|s| s.as_ref()).unwrap_or("");
            if v.is_empty() {
                continue;
            }
            any_val[i] = true;
            if all_i64[i] && v.parse::<i64>().is_err() {
                all_i64[i] = false;
            }
            if all_f64[i] && v.parse::<f64>().is_err() {
                all_f64[i] = false;
            }
            if !seen_many[i] {
                use std::hash::{Hash, Hasher};
                let mut h = std::collections::hash_map::DefaultHasher::new();
                v.hash(&mut h);
                seen[i].insert(h.finish());
                if seen[i].len() > 255 {
                    seen_many[i] = true;
                }
            }
        }
        nsampled += 1;
    }

    #[derive(Clone, PartialEq)]
    enum CT {
        Int64,
        Float64,
        StrDict,
        Str,
    }
    let mut col_types: Vec<CT> = (0..nc)
        .map(|i| {
            if !any_val[i] {
                return CT::Str;
            }
            if !force_str[i] && all_i64[i] {
                return CT::Int64;
            }
            if !force_str[i] && all_f64[i] {
                return CT::Float64;
            }
            if !seen_many[i] {
                return CT::StrDict;
            }
            CT::Str
        })
        .collect();

    // ── Pass 2: read full file directly into typed columns ───────────────────
    // No intermediate String storage for numeric columns — direct parse.
    let file2 = std::fs::File::open(path).map_err(|e| format!("open {path}: {e}"))?;
    let mut r2 = BufReader::new(file2);
    let mut skip = String::new();
    r2.read_line(&mut skip).map_err(|e| e.to_string())?; // skip header

    // Size every column once from the file length and the sampled line length. A fixed small capacity
    // that doubles on demand leaves up to 2x slack per column (and copies the column on each growth).
    let cap = if sample_eof || nsampled == 0 {
        nsampled
    } else {
        let file_len = std::fs::metadata(path).map(|m| m.len() as usize).unwrap_or(0);
        let avg = (sample_bytes as f64 / nsampled as f64).max(1.0);
        let est = (file_len.saturating_sub(hdr_bytes) as f64 / avg * 1.03) as usize;
        est.max(nsampled) + 1024
    };
    let mut i64_cols: Vec<Vec<Option<i64>>> =
        (0..nc).map(|i| if col_types[i] == CT::Int64 { Vec::with_capacity(cap) } else { vec![] }).collect();
    let mut f64_cols: Vec<Vec<Option<f64>>> =
        (0..nc).map(|i| if col_types[i] == CT::Float64 { Vec::with_capacity(cap) } else { vec![] }).collect();
    let mut str_cols: Vec<Vec<Option<String>>> =
        (0..nc).map(|i| if col_types[i] == CT::Str { Vec::with_capacity(cap) } else { vec![] }).collect();
    // StrDict state per column
    let mut sd_codes: Vec<Vec<u32>> =
        (0..nc).map(|i| if col_types[i] == CT::StrDict { Vec::with_capacity(cap) } else { vec![] }).collect();
    let mut sd_dict: Vec<Vec<String>> = vec![vec![]; nc];
    let mut sd_map: Vec<HashMap<String, u32>> = vec![HashMap::new(); nc];

    let mut line2 = String::new();
    let mut nr = 0usize;
    loop {
        line2.clear();
        if r2.read_line(&mut line2).map_err(|e| e.to_string())? == 0 {
            break;
        }
        let trimmed = line2.trim_end();
        if trimmed.is_empty() {
            continue;
        }
        nr += 1;
        let mut vals = Vec::with_capacity(nc);
        split_csv(trimmed, &mut vals);
        for i in 0..nc {
            let v: &str = vals.get(i).map(|s| s.as_ref()).unwrap_or("");
            match col_types[i] {
                CT::Int64 => i64_cols[i].push(if v.is_empty() { None } else { v.parse().ok() }),
                CT::Float64 => f64_cols[i].push(if v.is_empty() { None } else { v.parse().ok() }),
                CT::Str => str_cols[i].push(if v.is_empty() { None } else { Some(v.to_string()) }),
                CT::StrDict => {
                    if v.is_empty() {
                        sd_codes[i].push(u32::MAX);
                    } else if let Some(&code) = sd_map[i].get(v) {
                        sd_codes[i].push(code);
                    } else if sd_dict[i].len() < 255 {
                        let code = sd_dict[i].len() as u32;
                        sd_map[i].insert(v.to_string(), code);
                        sd_dict[i].push(v.to_string());
                        sd_codes[i].push(code);
                    } else {
                        // more distinct values than the sample suggested: this column is plain text after all.
                        // Rebuild what was read so far as strings and carry on in Str mode (never reuse a code).
                        let mut all: Vec<Option<String>> = sd_codes[i]
                            .iter()
                            .map(|&c| if c == u32::MAX { None } else { Some(sd_dict[i][c as usize].clone()) })
                            .collect();
                        all.push(Some(v.to_string()));
                        str_cols[i] = all;
                        sd_codes[i] = Vec::new();
                        sd_dict[i].clear();
                        sd_map[i].clear();
                        col_types[i] = CT::Str;
                    }
                }
            }
        }
    }

    // ── Build DataBlock ───────────────────────────────────────────────────────
    let mut columns = vec![];
    for (i, name) in headers.iter().enumerate() {
        let data = match col_types[i] {
            CT::Int64 => {
                let mut v = std::mem::take(&mut i64_cols[i]);
                v.shrink_to_fit();
                ColumnData::Int64(v)
            }
            CT::Float64 => {
                let mut v = std::mem::take(&mut f64_cols[i]);
                v.shrink_to_fit();
                ColumnData::Float64(v)
            }
            CT::Str => {
                let mut v = std::mem::take(&mut str_cols[i]);
                v.shrink_to_fit();
                ColumnData::Str(v)
            }
            CT::StrDict => {
                let mut codes = std::mem::take(&mut sd_codes[i]);
                codes.shrink_to_fit();
                ColumnData::StrDict { codes, dict: std::mem::take(&mut sd_dict[i]) }
            }
        };
        columns.push(Column { name: name.clone(), data });
    }
    ctx.register(table_name, DataBlock { columns, num_rows: nr });
    Ok(())
}

/// Stream the rows straight into one buffer (no per-row serde_json maps). Keys are written in sorted
/// order, exactly what the map-based path produced. Falls back to that path if stripped names collide.
fn block_to_json_stripped(block: &DataBlock) -> Vec<u8> {
    let mut keys: Vec<(String, usize)> = block
        .columns
        .iter()
        .enumerate()
        .map(|(i, col)| (col.name.rfind('.').map(|p| &col.name[p + 1..]).unwrap_or(&col.name).to_string(), i))
        .collect();
    keys.sort();
    if keys.windows(2).any(|w| w[0].0 == w[1].0) {
        return block_to_json_via_map(block).into_bytes();
    }
    let key_json: Vec<Vec<u8>> = keys
        .iter()
        .map(|(k, _)| {
            let mut b = serde_json::to_vec(k).unwrap_or_else(|_| b"\"\"".to_vec());
            b.push(b':');
            b
        })
        .collect();
    let mut out: Vec<u8> = Vec::with_capacity(64 + block.num_rows * 16 * keys.len().max(1));
    out.push(b'[');
    for r in 0..block.num_rows {
        if r > 0 {
            out.push(b',');
        }
        out.push(b'{');
        for (n, (_, ci)) in keys.iter().enumerate() {
            if n > 0 {
                out.push(b',');
            }
            out.extend_from_slice(&key_json[n]);
            write_cell(&mut out, &block.columns[*ci].data, r);
        }
        out.push(b'}');
    }
    out.push(b']');
    out
}

#[inline]
fn write_json_str(out: &mut Vec<u8>, s: &str) {
    // serde_json escapes only quote, backslash and bytes below 0x20; a string without them is written verbatim
    if s.bytes().all(|b| b >= 0x20 && b != b'"' && b != b'\\') {
        out.reserve(s.len() + 2);
        out.push(b'"');
        out.extend_from_slice(s.as_bytes());
        out.push(b'"');
    } else {
        let _ = serde_json::to_writer(&mut *out, s);
    }
}

/// One cell, written straight from the typed column (no `Value` / `String` clone). Same bytes as the
/// `get_value` based writer: a missing slot is `null`, non-finite floats are `null` (serde_json).
#[inline]
fn write_cell(out: &mut Vec<u8>, data: &ColumnData, r: usize) {
    match data {
        ColumnData::Int64(v) => match v.get(r) {
            Some(Some(i)) => {
                let _ = serde_json::to_writer(&mut *out, i);
            }
            _ => out.extend_from_slice(b"null"),
        },
        ColumnData::Float64(v) => match v.get(r) {
            Some(Some(f)) => {
                let _ = serde_json::to_writer(&mut *out, f);
            }
            _ => out.extend_from_slice(b"null"),
        },
        ColumnData::Bool(v) => match v.get(r) {
            Some(Some(true)) => out.extend_from_slice(b"true"),
            Some(Some(false)) => out.extend_from_slice(b"false"),
            _ => out.extend_from_slice(b"null"),
        },
        ColumnData::Str(v) => match v.get(r) {
            Some(Some(s)) => write_json_str(out, s),
            _ => out.extend_from_slice(b"null"),
        },
        ColumnData::StrDict { codes, dict } => {
            let c = codes.get(r).copied().unwrap_or(u32::MAX);
            match if c == u32::MAX { None } else { dict.get(c as usize) } {
                Some(s) => write_json_str(out, s),
                None => out.extend_from_slice(b"null"),
            }
        }
    }
}

fn block_to_json_via_map(block: &DataBlock) -> String {
    let mut rows = vec![];
    for r in 0..block.num_rows {
        let mut obj = serde_json::Map::new();
        for col in &block.columns {
            let key = col.name.rfind('.').map(|i| &col.name[i + 1..]).unwrap_or(&col.name).to_string();
            let val = col.data.get_value(r);
            let jv = match val {
                kore_core::Value::Int(i) => serde_json::json!(i),
                kore_core::Value::Float(f) => serde_json::json!(f),
                kore_core::Value::Bool(b) => serde_json::json!(b),
                kore_core::Value::Str(s) => serde_json::json!(s),
                kore_core::Value::Array(_) => serde_json::json!([]),
                kore_core::Value::Map(_) => serde_json::json!({}),
                kore_core::Value::Null => serde_json::Value::Null,
            };
            obj.insert(key, jv);
        }
        rows.push(serde_json::Value::Object(obj));
    }
    serde_json::to_string(&rows).unwrap_or_else(|_| "[]".into())
}

#[cfg(test)]
mod csv_loader_tests {
    use super::*;

    #[test]
    fn csv_loader_never_replaces_values_and_handles_quoting() {
        use std::io::Write;
        let path = std::env::temp_dir().join(format!("kore_csv_loader_{}.csv", std::process::id()));
        {
            let mut f = std::fs::File::create(&path).unwrap();
            writeln!(f, "id,name,grp,note").unwrap();
            for i in 1..=3000 {
                // names share a 16-byte prefix; grp looks low-cardinality for 2500 rows, then explodes
                let grp = if i <= 2500 { format!("g{}", i % 5) } else { format!("late-{i}") };
                let note = match i % 3 {
                    0 => "\"a, b\"".to_string(),
                    1 => "\"say \"\"hi\"\"\"".to_string(),
                    _ => String::new(),
                };
                writeln!(f, "{i},\"Customer#{i:09}\",{grp},{note}").unwrap();
            }
        }
        let mut ctx = KqlContext::new();
        load_csv_into(&mut ctx, "t", path.to_str().unwrap()).unwrap();
        let text = |sql: &str| -> Option<String> {
            let b = ctx.query(sql).unwrap();
            match &b.columns[0].data {
                ColumnData::Str(v) => v[0].clone(),
                ColumnData::StrDict { codes, dict } => dict.get(codes[0] as usize).cloned(),
                other => panic!("unexpected column type {other:?}"),
            }
        };
        assert_eq!(text("select name from t where id = 1").as_deref(), Some("Customer#000000001"));
        assert_eq!(text("select name from t where id = 2999").as_deref(), Some("Customer#000002999"));
        let distinct = ctx.query("select count(distinct name) as d from t").unwrap();
        // COUNT is a whole number (BIGINT in Spark); older builds returned it as DOUBLE
        assert!(
            matches!(&distinct.columns[0].data, ColumnData::Int64(v) if v[0] == Some(3000))
                || matches!(&distinct.columns[0].data, ColumnData::Float64(v) if v[0] == Some(3000.0)),
            "all 3000 names must stay distinct"
        );
        assert_eq!(text("select grp from t where id = 2999").as_deref(), Some("late-2999"));
        assert_eq!(text("select grp from t where id = 7").as_deref(), Some("g2"));
        assert_eq!(text("select note from t where id = 3").as_deref(), Some("a, b"));
        assert_eq!(text("select note from t where id = 4").as_deref(), Some("say \"hi\""));
        std::fs::remove_file(path).ok();
    }
}

#[cfg(test)]
mod json_tests {
    use super::*;

    #[test]
    fn typed_json_writer_matches_value_based_writer_byte_for_byte() {
        let floats = [
            0.0,
            -0.0,
            1.0,
            -1.5,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::MAX,
            f64::MIN_POSITIVE,
            5e-324,
            1e21,
            1e-7,
            123456789.123456789,
            0.1 + 0.2,
            1e300,
            -1e-300,
        ];
        let mut fv: Vec<Option<f64>> = floats.iter().map(|&f| Some(f)).collect();
        // pseudo random bit patterns (includes subnormals, NaNs, infinities)
        let mut x: u64 = 0x9E3779B97F4A7C15;
        for _ in 0..2000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            fv.push(Some(f64::from_bits(x)));
        }
        fv.push(None);
        let n = fv.len();
        let strs = [
            "",
            "plain",
            "quo\"te",
            "back\\slash",
            "trail\\",
            "tab\tnl\ncr\r",
            "\u{0}\u{1}\u{1f}",
            "del\u{7f}",
            "caf\u{e9} \u{4e2d}\u{6587} \u{1F600}",
            "</script>",
            "\u{2028}\u{2029}",
            "a'b",
        ];
        let sv: Vec<Option<String>> =
            (0..n).map(|i| if i % 9 == 0 { None } else { Some(strs[i % strs.len()].to_string()) }).collect();
        let dict: Vec<String> = strs.iter().map(|s| s.to_string()).collect();
        let codes: Vec<u32> = (0..n).map(|i| if i % 7 == 0 { u32::MAX } else { (i % strs.len()) as u32 }).collect();
        let iv: Vec<Option<i64>> = (0..n)
            .map(|i| match i % 6 {
                0 => None,
                1 => Some(i64::MIN),
                2 => Some(i64::MAX),
                3 => Some(0),
                4 => Some(-(i as i64)),
                _ => Some(i as i64),
            })
            .collect();
        let bv: Vec<Option<bool>> = (0..n)
            .map(|i| match i % 3 {
                0 => None,
                1 => Some(true),
                _ => Some(false),
            })
            .collect();
        let block = DataBlock::new(vec![
            Column { name: "t.f".into(), data: ColumnData::Float64(fv) },
            Column { name: "s".into(), data: ColumnData::Str(sv) },
            Column { name: "d".into(), data: ColumnData::StrDict { codes, dict } },
            Column { name: "i".into(), data: ColumnData::Int64(iv) },
            Column { name: "b".into(), data: ColumnData::Bool(bv) },
        ])
        .unwrap();
        let new = block_to_json_stripped(&block);
        let old = block_to_json_via_map(&block).into_bytes();
        // the map based writer sorts keys too (serde_json::Map is a BTreeMap)
        assert_eq!(String::from_utf8(new).unwrap(), String::from_utf8(old).unwrap());
    }
}

#[cfg(test)]
mod session_ffi_tests {
    use super::*;

    fn cstr(s: &str) -> CString {
        CString::new(s).unwrap()
    }

    unsafe fn query_cols(sess: *mut KoreSession, sql: &str) -> Result<serde_json::Value, String> {
        let q = cstr(sql);
        let p = kore_session_query_columns(sess, q.as_ptr());
        if p.is_null() {
            let e = kore_last_error();
            return Err(if e.is_null() { String::new() } else { CStr::from_ptr(e).to_string_lossy().into_owned() });
        }
        let text = CStr::from_ptr(p).to_str().unwrap().to_string();
        kore_free_string(p);
        Ok(serde_json::from_str(&text).unwrap())
    }

    #[test]
    fn laws_register_use_and_report() {
        unsafe {
            let sess = kore_session_new();
            let block = DataBlock::new(vec![
                kore_core::Column::int64("k", (0..1000).map(|i| Some(i % 3)).collect()),
                kore_core::Column::float64("x", (0..1000).map(|i| Some(if i % 3 == 2 { 0.0 } else { 1.5 })).collect()),
            ])
            .unwrap();
            (*sess).ctx.register("t", block);
            let p = kore_session_register_laws(
                sess,
                cstr("t").as_ptr(),
                cstr("thr|x|150\nimp|k|2|x|0\nimp|k|1|x|0\ndur|a|b|4").as_ptr(),
            );
            assert!(!p.is_null());
            let r: serde_json::Value = serde_json::from_str(CStr::from_ptr(p).to_str().unwrap()).unwrap();
            kore_free_string(p);
            assert_eq!(r["accepted"], serde_json::json!(["thr|x|150", "imp|k|2|x|0"]));
            assert_eq!(r["rejected"][0][0], "imp|k|1|x|0");
            assert_eq!(r["rejected"][0][1], 333);
            assert_eq!(r["unsupported"].as_array().unwrap().len(), 1);
            let got = query_cols(sess, "SELECT COUNT(*) AS n FROM t WHERE k = 2 AND x > 0").unwrap();
            assert_eq!(got["columns"][0][0], 0);
            let u = kore_session_laws_used(sess);
            let used: Vec<String> = serde_json::from_str(CStr::from_ptr(u).to_str().unwrap()).unwrap();
            kore_free_string(u);
            assert!(used.iter().any(|l| l.starts_with("law imp|k|2|x|0")), "{used:?}");
            assert_eq!(kore_session_set_laws_enabled(sess, 0), 0);
            query_cols(sess, "SELECT COUNT(*) AS n FROM t WHERE k = 2 AND x > 0").unwrap();
            let u = kore_session_laws_used(sess);
            assert_eq!(CStr::from_ptr(u).to_str().unwrap(), "[]");
            kore_free_string(u);
            kore_session_free(sess);
        }
    }

    #[test]
    fn dquote_reading_per_session() {
        unsafe {
            let sess = kore_session_new();
            (*sess).ctx.register("t", DataBlock::new(vec![kore_core::Column::int64("d", vec![Some(5)])]).unwrap());
            let sql = "SELECT \"d\" AS v FROM t";
            assert_eq!(query_cols(sess, sql).unwrap()["columns"][0][0], 5);
            assert_eq!(kore_session_set_dquote_strings(sess, 1), 0);
            assert_eq!(query_cols(sess, sql).unwrap()["columns"][0][0], "d");
            assert_eq!(kore_session_set_dquote_strings(sess, 0), 0);
            assert_eq!(query_cols(sess, sql).unwrap()["columns"][0][0], 5);
            assert_eq!(kore_session_set_dquote_strings(std::ptr::null_mut(), 1), -1);
            kore_session_free(sess);
        }
    }

    #[test]
    fn columns_json_keeps_order_types_precision_and_every_row() {
        let n = 150_000usize;
        let block = DataBlock::new(vec![
            Column {
                name: "z".into(),
                data: ColumnData::Int64(
                    (0..n as i64).map(|i| if i % 10 == 3 { None } else { Some(i * 1_000_000_007) }).collect(),
                ),
            },
            Column {
                name: "a".into(),
                data: ColumnData::Float64((0..n).map(|i| Some(i as f64 / 3.0 + 0.1)).collect()),
            },
            Column {
                name: "s".into(),
                data: ColumnData::Str(
                    (0..n).map(|i| if i % 7 == 0 { None } else { Some(format!("q\"{i}")) }).collect(),
                ),
            },
            Column { name: "b".into(), data: ColumnData::Bool((0..n).map(|i| Some(i % 2 == 0)).collect()) },
        ])
        .unwrap();
        unsafe {
            let b = kore_block_new();
            (*b).inner = block;
            let sess = kore_session_new();
            assert_eq!(kore_session_register_block(sess, cstr("t").as_ptr(), b), 0);
            kore_block_free(b);
            let v = query_cols(sess, "SELECT z, a, s, b FROM t").unwrap();
            // the engine's own names (qualified by table here), in SELECT order
            assert_eq!(v["names"], serde_json::json!(["t.z", "t.a", "t.s", "t.b"]));
            assert_eq!(v["types"], serde_json::json!(["int64", "float64", "str", "bool"]));
            assert_eq!(v["num_rows"], serde_json::json!(n));
            let cols = v["columns"].as_array().unwrap();
            assert_eq!(cols[0].as_array().unwrap().len(), n);
            assert_eq!(cols[0][5].as_i64(), Some(5 * 1_000_000_007));
            assert!(cols[0][3].is_null());
            assert_eq!(cols[1][149_999].as_f64(), Some(149_999f64 / 3.0 + 0.1));
            assert_eq!(cols[2][1].as_str(), Some("q\"1"));
            assert!(cols[2][0].is_null());
            assert_eq!(cols[3][0].as_bool(), Some(true));
            assert_eq!(kore_session_query_num_rows(sess, cstr("SELECT z FROM t").as_ptr()), n as i64);
            let c = query_cols(sess, "SELECT COUNT(*) AS n FROM t").unwrap();
            assert_eq!(c["types"][0], "int64");
            assert_eq!(c["columns"][0][0].as_i64(), Some(n as i64));
            let e = query_cols(sess, "SELECT x FROM no_such_table").unwrap_err();
            assert!(!e.is_empty());
            kore_session_free(sess);
        }
    }

    #[test]
    fn non_finite_floats_are_tokens() {
        let block = DataBlock::new(vec![Column {
            name: "f".into(),
            data: ColumnData::Float64(vec![
                Some(f64::NAN),
                Some(f64::INFINITY),
                Some(f64::NEG_INFINITY),
                None,
                Some(-0.0),
            ]),
        }])
        .unwrap();
        let text = String::from_utf8(block_to_columns_json(&block)).unwrap();
        assert!(text.ends_with("\"columns\":[[NaN,Infinity,-Infinity,null,-0.0]]}"), "{text}");
    }

    #[test]
    fn load_csv_rfc_handles_quoted_line_breaks_and_reports_short_rows() {
        use std::io::Write;
        let path = std::env::temp_dir().join(format!("kore_ffi_rfc_{}.csv", std::process::id()));
        {
            let mut f = std::fs::File::create(&path).unwrap();
            write!(f, "id,note,x\n1,\"two\nlines, \"\"q\"\"\",1.5\n2,plain\n3,,2.5\n").unwrap();
        }
        let sess = kore_session_new();
        unsafe {
            let p = cstr(path.to_str().unwrap());
            assert_eq!(kore_session_load_csv_rfc(sess, cstr("t").as_ptr(), p.as_ptr(), 0), 1);
            assert_eq!(kore_session_row_count(sess, cstr("t").as_ptr()), 3);
            let v = query_cols(sess, "SELECT note FROM t WHERE id = 1").unwrap();
            assert_eq!(v["columns"][0][0].as_str(), Some("two\nlines, \"q\""));
            assert_eq!(kore_session_load_csv_rfc(sess, cstr("u").as_ptr(), p.as_ptr(), 1), -1);
            kore_session_free(sess);
        }
        std::fs::remove_file(path).ok();
    }
}
