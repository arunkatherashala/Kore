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

use kore_core::{Column, ColumnData, DataBlock};
use kore_join::{HashJoin, JoinConfig};
use kore_core::JoinType;
use kore_ml2::{GradientBoostingRegressor, RandomForestClassifier, RandomForestRegressor};
use kore_ml3::{KNearestNeighbors, LinearRegressor, LogisticRegressor, LinearSVM};
mod arrow_read;

extern crate kore_io;
extern crate kore_parquet;

// ─── Error buffer ─────────────────────────────────────────────────────────────

thread_local! {
    static LAST_ERROR: std::cell::RefCell<Option<CString>> = std::cell::RefCell::new(None);
}

fn set_error(msg: impl Into<Vec<u8>>) {
    LAST_ERROR.with(|e| *e.borrow_mut() = Some(CString::new(msg).unwrap_or_default()));
}

/// Returns a pointer to the last error message, or NULL if no error.
/// The pointer is valid until the next KORE call on this thread.
#[no_mangle]
pub extern "C" fn kore_last_error() -> *const c_char {
    ffi_guard("kore_last_error", std::ptr::null(), || {
    LAST_ERROR.with(|e| e.borrow().as_ref().map_or(std::ptr::null(), |s| s.as_ptr()))
    })
}

// ─── Panic containment ────────────────────────────────────────────────────────

#[cfg(test)]
thread_local! {
    /// Test-only: when set, every guarded export panics on entry.
    static FORCE_PANIC: std::cell::Cell<bool> = std::cell::Cell::new(false);
}

/// Run an export body so that a panic never unwinds across the C boundary.
/// On panic: record "panic in <fn>: <msg>" for `kore_last_error` and return
/// `default`, which is the export's existing error value (null / -1 / 0 / unit).
fn ffi_guard<T>(name: &str, default: T, f: impl FnOnce() -> T) -> T {
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        #[cfg(test)]
        if FORCE_PANIC.with(|c| c.get()) { panic!("injected test panic"); }
        f()
    }));
    match r {
        Ok(v) => v,
        Err(p) => {
            let msg = p.downcast_ref::<&str>().map(|s| s.to_string())
                .or_else(|| p.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown".to_string());
            // set_error itself must not panic (it cannot: CString::new errors are defaulted).
            set_error(format!("panic in {}: {}", name, msg).replace('\0', " "));
            default
        }
    }
}

// ─── DataBlock handle ─────────────────────────────────────────────────────────

pub struct KoreBlock {
    pub inner: DataBlock,
}

/// Create an empty DataBlock.
#[no_mangle]
pub extern "C" fn kore_block_new() -> *mut KoreBlock {
    ffi_guard("kore_block_new", std::ptr::null_mut(), || {
    Box::into_raw(Box::new(KoreBlock {
        inner: DataBlock { columns: vec![], num_rows: 0 },
    }))
    })
}

/// Free a DataBlock handle.
#[no_mangle]
pub unsafe extern "C" fn kore_block_free(ptr: *mut KoreBlock) {
    ffi_guard("kore_block_free", (), || {
    if !ptr.is_null() {
        let mut b = Box::from_raw(ptr);
        // a million small String frees take about 40 ms serially; free large string columns in parallel
        for col in b.inner.columns.iter_mut() {
            if let ColumnData::Str(v) = &mut col.data {
                if v.len() >= 65_536 {
                    use rayon::prelude::*;
                    std::mem::take(v).into_par_iter().for_each(drop);
                }
            }
        }
        drop(b);
    }
    })
}

/// Returns the number of rows in the block.
#[no_mangle]
pub unsafe extern "C" fn kore_block_num_rows(ptr: *const KoreBlock) -> u64 {
    ffi_guard("kore_block_num_rows", 0, || {
    if ptr.is_null() { return 0; }
    (*ptr).inner.num_rows as u64
    })
}

/// Returns the number of columns in the block.
#[no_mangle]
pub unsafe extern "C" fn kore_block_num_cols(ptr: *const KoreBlock) -> u32 {
    ffi_guard("kore_block_num_cols", 0, || {
    if ptr.is_null() { return 0; }
    (*ptr).inner.columns.len() as u32
    })
}

/// Add an f64 column to a block.
/// `data` is a pointer to `len` doubles (NaN = null).
#[no_mangle]
pub unsafe extern "C" fn kore_block_add_f64(
    ptr:  *mut KoreBlock,
    name: *const c_char,
    data: *const c_double,
    len:  u64,
) -> c_int {
    ffi_guard("kore_block_add_f64", -1, || {
    if ptr.is_null() || name.is_null() || data.is_null() { return -1; }
    let name = match CStr::from_ptr(name).to_str() { Ok(s) => s.to_string(), Err(_) => return -1 };
    let slice = std::slice::from_raw_parts(data, len as usize);
    let vals: Vec<Option<f64>> = slice.iter().map(|&v| if v.is_nan() { None } else { Some(v) }).collect();
    let num_rows = vals.len();
    (*ptr).inner.columns.push(Column { name, data: ColumnData::Float64(vals) });
    (*ptr).inner.num_rows = num_rows;
    0
    })
}

/// Add an i64 column (i64::MIN = null sentinel).
#[no_mangle]
pub unsafe extern "C" fn kore_block_add_i64(
    ptr:  *mut KoreBlock,
    name: *const c_char,
    data: *const c_longlong,
    len:  u64,
) -> c_int {
    ffi_guard("kore_block_add_i64", -1, || {
    if ptr.is_null() || name.is_null() || data.is_null() { return -1; }
    let name = match CStr::from_ptr(name).to_str() { Ok(s) => s.to_string(), Err(_) => return -1 };
    let slice = std::slice::from_raw_parts(data, len as usize);
    let vals: Vec<Option<i64>> = slice.iter()
        .map(|&v| if v == i64::MIN { None } else { Some(v) }).collect();
    let num_rows = vals.len();
    (*ptr).inner.columns.push(Column { name, data: ColumnData::Int64(vals) });
    (*ptr).inner.num_rows = num_rows;
    0
    })
}

/// Add a string column. `data` is an array of C string pointers (NULL = null).
#[no_mangle]
pub unsafe extern "C" fn kore_block_add_str(
    ptr:  *mut KoreBlock,
    name: *const c_char,
    data: *const *const c_char,
    len:  u64,
) -> c_int {
    ffi_guard("kore_block_add_str", -1, || {
    if ptr.is_null() || name.is_null() || data.is_null() { return -1; }
    let name = match CStr::from_ptr(name).to_str() { Ok(s) => s.to_string(), Err(_) => return -1 };
    let ptrs = std::slice::from_raw_parts(data, len as usize);
    let vals: Vec<Option<String>> = ptrs.iter().map(|&p| {
        if p.is_null() { None }
        else { CStr::from_ptr(p).to_str().ok().map(|s| s.to_string()) }
    }).collect();
    let num_rows = vals.len();
    (*ptr).inner.columns.push(Column { name, data: ColumnData::Str(vals) });
    (*ptr).inner.num_rows = num_rows;
    0
    })
}

/// Read f64 column values into a caller-provided buffer.  Returns number of values written.
#[no_mangle]
pub unsafe extern "C" fn kore_block_get_f64(
    ptr:    *const KoreBlock,
    col:    *const c_char,
    out:    *mut c_double,
    maxlen: u64,
) -> i64 {
    ffi_guard("kore_block_get_f64", -1, || {
    if ptr.is_null() || col.is_null() || out.is_null() { return -1; }
    let col_name = match CStr::from_ptr(col).to_str() { Ok(s) => s, Err(_) => return -1 };
    let block = &(*ptr).inner;
    let column = match block.columns.iter().find(|c| c.name == col_name) {
        Some(c) => c, None => { set_error(format!("column not found: {col_name}")); return -1; }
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
        _ => { set_error("column is not f64"); -1 }
    }
    })
}

/// Read a string column value at index. Returns a C string (caller must free with kore_free_string).
#[no_mangle]
pub unsafe extern "C" fn kore_block_get_str(
    ptr: *const KoreBlock,
    col: *const c_char,
    idx: u64,
) -> *mut c_char {
    ffi_guard("kore_block_get_str", std::ptr::null_mut(), || {
    if ptr.is_null() || col.is_null() { return std::ptr::null_mut(); }
    let col_name = match CStr::from_ptr(col).to_str() { Ok(s) => s, Err(_) => return std::ptr::null_mut() };
    let block = &(*ptr).inner;
    let column = match block.columns.iter().find(|c| c.name == col_name) {
        Some(c) => c, None => return std::ptr::null_mut(),
    };
    let i = idx as usize;
    let s = match &column.data {
        ColumnData::Str(v) => v.get(i).and_then(|o| o.as_ref()),
        ColumnData::StrDict { codes, dict } => codes.get(i).and_then(|&c| if c == kore_core::DICT_NULL { None } else { dict.get(c as usize) }),
        _ => None,
    };
    match s {
        Some(val) => CString::new(val.as_str()).map(|cs| cs.into_raw()).unwrap_or(std::ptr::null_mut()),
        None => std::ptr::null_mut(),
    }
    })
}

// ─── HashJoin ─────────────────────────────────────────────────────────────────

/// Perform a HashJoin. join_type: 0=inner, 1=left, 2=full.
/// Returns a new KoreBlock (caller owns it — must call kore_block_free).
#[no_mangle]
pub unsafe extern "C" fn kore_hash_join(
    left:       *const KoreBlock,
    right:      *const KoreBlock,
    left_key:   *const c_char,
    right_key:  *const c_char,
    join_type:  c_int,
) -> *mut KoreBlock {
    ffi_guard("kore_hash_join", std::ptr::null_mut(), || {
    if left.is_null() || right.is_null() || left_key.is_null() || right_key.is_null() {
        set_error("null pointer");
        return std::ptr::null_mut();
    }
    let lk = match CStr::from_ptr(left_key).to_str()  { Ok(s) => s.to_string(), Err(_) => { set_error("bad lk"); return std::ptr::null_mut(); } };
    let rk = match CStr::from_ptr(right_key).to_str() { Ok(s) => s.to_string(), Err(_) => { set_error("bad rk"); return std::ptr::null_mut(); } };
    let jt = match join_type { 1 => JoinType::Left, 2 => JoinType::Full, _ => JoinType::Inner };
    let cfg = JoinConfig { left_key: lk, right_key: rk, join_type: jt };
    match HashJoin::join(&(*left).inner, &(*right).inner, &cfg) {
        Ok(block) => Box::into_raw(Box::new(KoreBlock { inner: block })),
        Err(e)    => { set_error(format!("{e}")); std::ptr::null_mut() }
    }
    })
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
    ffi_guard("kore_model_new", std::ptr::null_mut(), || {
    let inner = match model_type {
        0 => KoreModelInner::RfReg(RandomForestRegressor::new(param1 as usize, param2 as usize)),
        1 => KoreModelInner::RfClf(RandomForestClassifier::new(param1 as usize, param2 as usize)),
        2 => KoreModelInner::GBM(GradientBoostingRegressor::new(param1 as usize, 0.1, param2 as usize)),
        3 => KoreModelInner::LinReg(LinearRegressor::new(1e-8)),
        4 => KoreModelInner::Logistic(LogisticRegressor::new(0.1, param1 as usize, 32, 1e-4)),
        5 => KoreModelInner::KNN(KNearestNeighbors::new_regressor(param1 as usize)),
        6 => KoreModelInner::KNN(KNearestNeighbors::new_classifier(param1 as usize)),
        7 => KoreModelInner::SVM(LinearSVM::new(0.01, param1 as usize)),
        _ => { set_error(format!("unknown model_type {model_type}")); return std::ptr::null_mut(); }
    };
    Box::into_raw(Box::new(KoreModel { inner }))
    })
}

#[no_mangle]
pub unsafe extern "C" fn kore_model_free(ptr: *mut KoreModel) {
    ffi_guard("kore_model_free", (), || {
    if !ptr.is_null() { drop(Box::from_raw(ptr)); }
    })
}

/// Fit a model.  x_flat is a row-major flat array of n_rows×n_cols doubles.
/// Returns 0 on success, -1 on error.
#[no_mangle]
pub unsafe extern "C" fn kore_model_fit(
    model:  *mut KoreModel,
    x_flat: *const c_double,
    n_rows: u64,
    n_cols: u64,
    y:      *const c_double,
) -> c_int {
    ffi_guard("kore_model_fit", -1, || {
    if model.is_null() || x_flat.is_null() || y.is_null() { return -1; }
    let nr = n_rows as usize;
    let nc = n_cols as usize;
    let x_raw = std::slice::from_raw_parts(x_flat, nr * nc);
    let y_raw = std::slice::from_raw_parts(y, nr);
    let x: Vec<Vec<f64>> = (0..nr).map(|i| x_raw[i*nc..(i+1)*nc].to_vec()).collect();
    let y_vec: Vec<f64>  = y_raw.to_vec();
    let m = &mut (*model).inner;
    match m {
        KoreModelInner::RfReg(m)   => m.fit_raw(&x, &y_vec),
        KoreModelInner::RfClf(m)   => m.fit_raw(&x, &y_vec),
        KoreModelInner::GBM(m)     => m.fit_raw(&x, &y_vec),
        KoreModelInner::LinReg(m)  => m.fit_raw(&x, &y_vec),
        KoreModelInner::Logistic(m)=> m.fit_raw(&x, &y_vec),
        KoreModelInner::KNN(m)     => m.fit_raw(&x, &y_vec),
        KoreModelInner::SVM(m)     => m.fit_raw(&x, &y_vec),
    }
    0
    })
}

/// Predict.  out must have space for n_rows doubles.  Returns 0 on success.
#[no_mangle]
pub unsafe extern "C" fn kore_model_predict(
    model:  *const KoreModel,
    x_flat: *const c_double,
    n_rows: u64,
    n_cols: u64,
    out:    *mut c_double,
) -> c_int {
    ffi_guard("kore_model_predict", -1, || {
    if model.is_null() || x_flat.is_null() || out.is_null() { return -1; }
    let nr = n_rows as usize;
    let nc = n_cols as usize;
    let x_raw = std::slice::from_raw_parts(x_flat, nr * nc);
    let x: Vec<Vec<f64>> = (0..nr).map(|i| x_raw[i*nc..(i+1)*nc].to_vec()).collect();
    let preds = match &(*model).inner {
        KoreModelInner::RfReg(m)   => m.predict_raw(&x),
        KoreModelInner::RfClf(m)   => m.predict_raw(&x),
        KoreModelInner::GBM(m)     => m.predict_raw(&x),
        KoreModelInner::LinReg(m)  => m.predict_raw(&x),
        KoreModelInner::Logistic(m)=> m.predict_raw(&x),
        KoreModelInner::KNN(m)     => m.predict_raw(&x),
        KoreModelInner::SVM(m)     => m.predict_raw(&x),
    };
    let out_slice = std::slice::from_raw_parts_mut(out, nr);
    out_slice.copy_from_slice(&preds);
    0
    })
}

// ══════════════════════════════════════════════════════════════════════════════
//  SQL SESSION API  —  Universal query interface for all language bindings
//  Same logic as kore-python but exposed through the unified kore_ffi library.
//  All 7 languages (Python, Java, Node.js, Go, C#, R, Ruby) use these calls.
// ══════════════════════════════════════════════════════════════════════════════

use kore_sql::KqlContext;

pub struct KoreSession {
    ctx: KqlContext,
}

/// Create a new SQL session.  Returns an opaque handle; free with kore_session_free.
#[no_mangle]
pub extern "C" fn kore_session_new() -> *mut KoreSession {
    ffi_guard("kore_session_new", std::ptr::null_mut(), || {
    Box::into_raw(Box::new(KoreSession { ctx: KqlContext::new() }))
    })
}

/// Free a session created by kore_session_new.
#[no_mangle]
pub unsafe extern "C" fn kore_session_free(ptr: *mut KoreSession) {
    ffi_guard("kore_session_free", (), || {
    if !ptr.is_null() { drop(Box::from_raw(ptr)); }
    })
}

/// Load a CSV file as a named table.  Returns 0 on success, -1 on error.
#[no_mangle]
pub unsafe extern "C" fn kore_session_load_csv(
    sess:  *mut KoreSession,
    table: *const c_char,
    path:  *const c_char,
) -> c_int {
    ffi_guard("kore_session_load_csv", -1, || {
    let s = match (ptr_to_str(table), ptr_to_str(path)) {
        (Some(t), Some(p)) => (t, p),
        _ => { set_error("null pointer in kore_session_load_csv"); return -1; }
    };
    if sess.is_null() { set_error("null session"); return -1; }
    match load_csv_into(&mut (*sess).ctx, s.0, s.1) {
        Ok(_)  => 0,
        Err(e) => { set_error(e); -1 }
    }
    })
}

/// Load a .kore native binary file as a named table. Returns 0 on success, -1 on error.
/// The .kore format is KORE's own columnar binary format — much faster to load than CSV.
#[no_mangle]
pub unsafe extern "C" fn kore_session_load_kore(
    sess:  *mut KoreSession,
    table: *const c_char,
    path:  *const c_char,
) -> c_int {
    ffi_guard("kore_session_load_kore", -1, || {
    let s = match (ptr_to_str(table), ptr_to_str(path)) {
        (Some(t), Some(p)) => (t, p),
        _ => { set_error("null pointer in kore_session_load_kore"); return -1; }
    };
    if sess.is_null() { set_error("null session"); return -1; }
    match kore_io::KoreReader::read_file(std::path::Path::new(s.1)) {
        Ok(block) => { (*sess).ctx.register(s.0, block); 0 }
        Err(e) => { set_error(format!("{e}")); -1 }
    }
    })
}

/// Save a registered table to .kore native binary format. Returns 0 on success, -1 on error.
#[no_mangle]
pub unsafe extern "C" fn kore_session_save_kore(
    sess:  *const KoreSession,
    table: *const c_char,
    path:  *const c_char,
) -> c_int {
    ffi_guard("kore_session_save_kore", -1, || {
    let s = match (ptr_to_str(table), ptr_to_str(path)) {
        (Some(t), Some(p)) => (t, p),
        _ => { set_error("null pointer in kore_session_save_kore"); return -1; }
    };
    if sess.is_null() { set_error("null session"); return -1; }
    match (*sess).ctx.get(s.0) {
        None => { set_error(format!("table not found: {}", s.0)); -1 }
        Some(block) => {
            match kore_io::KoreWriter::write_file(std::path::Path::new(s.1), block) {
                Ok(_)  => 0,
                Err(e) => { set_error(format!("{e}")); -1 }
            }
        }
    }
    })
}

/// Load an Apache Parquet file as a named table. Returns 0 on success, -1 on error.
#[no_mangle]
pub unsafe extern "C" fn kore_session_load_parquet(
    sess:  *mut KoreSession,
    table: *const c_char,
    path:  *const c_char,
) -> c_int {
    ffi_guard("kore_session_load_parquet", -1, || {
    let s = match (ptr_to_str(table), ptr_to_str(path)) {
        (Some(t), Some(p)) => (t, p),
        _ => { set_error("null pointer in kore_session_load_parquet"); return -1; }
    };
    if sess.is_null() { set_error("null session"); return -1; }
    match kore_parquet::ParquetReader::new(s.1).read() {
        Ok(block) => { (*sess).ctx.register(s.0, block); 0 }
        Err(e) => { set_error(format!("{e}")); -1 }
    }
    })
}

/// Register a DataBlock as a named table inside a session.
/// The session takes a COPY of the block data.
#[no_mangle]
pub unsafe extern "C" fn kore_session_register_block(
    sess:  *mut KoreSession,
    table: *const c_char,
    block: *const KoreBlock,
) -> c_int {
    ffi_guard("kore_session_register_block", -1, || {
    if sess.is_null() || block.is_null() { return -1; }
    let name = match ptr_to_str(table) { Some(s) => s, None => return -1 };
    (*sess).ctx.register(name, (*block).inner.clone());
    0
    })
}

/// Execute a SQL query and return the result as a JSON UTF-8 string.
/// The caller MUST free the returned string with kore_free_string.
/// Returns NULL on error (check kore_last_error()).
#[no_mangle]
pub unsafe extern "C" fn kore_session_query(
    sess: *mut KoreSession,
    sql:  *const c_char,
) -> *mut c_char {
    ffi_guard("kore_session_query", std::ptr::null_mut(), || {
    if sess.is_null() { set_error("null session"); return std::ptr::null_mut(); }
    let sql_str = match ptr_to_str(sql) { Some(s) => s, None => { set_error("null sql"); return std::ptr::null_mut(); } };
    match kore_sql::query(sql_str, &(*sess).ctx) {
        Ok(block)  => {
            let json = block_to_json_stripped(&block);
            CString::new(json).map(|cs| cs.into_raw()).unwrap_or(std::ptr::null_mut())
        }
        Err(e) => { set_error(format!("{e}")); std::ptr::null_mut() }
    }
    })
}

/// Return the row count of a registered table, or -1 if not found.
#[no_mangle]
pub unsafe extern "C" fn kore_session_row_count(
    sess:  *const KoreSession,
    table: *const c_char,
) -> i64 {
    ffi_guard("kore_session_row_count", -1, || {
    if sess.is_null() { return -1; }
    let name = match ptr_to_str(table) { Some(s) => s, None => return -1 };
    (*sess).ctx.get(name).map(|b| b.num_rows as i64).unwrap_or(-1)
    })
}

/// Free a string returned by kore_session_query.
#[no_mangle]
pub unsafe extern "C" fn kore_free_string(s: *mut c_char) {
    ffi_guard("kore_free_string", (), || {
    if !s.is_null() { drop(CString::from_raw(s)); }
    })
}

// ── File I/O — kore_write_file / kore_read_file / kore_crc32 ─────────────────

/// Write a DataBlock to a .kore binary file.
/// Returns 0 on success, -1 on error (call kore_last_error() for message).
#[no_mangle]
pub unsafe extern "C" fn kore_write_file(
    path: *const c_char,
    block: *const KoreBlock,
) -> c_int {
    ffi_guard("kore_write_file", -1, || {
    let path = match ptr_to_str(path) {
        Some(p) => p,
        None => { set_error("kore_write_file: null path"); return -1; }
    };
    let block = match block.as_ref() {
        Some(b) => &b.inner,
        None    => { set_error("kore_write_file: null block"); return -1; }
    };
    match kore_store::KoreWriter::write_file(std::path::Path::new(path), block) {
        Ok(_)  => 0,
        Err(e) => { set_error(e.to_string()); -1 }
    }
    })
}

/// Read a .kore binary file into a new DataBlock handle.
/// Returns NULL on error (call kore_last_error() for message).
/// Caller must free with kore_block_free().
#[no_mangle]
pub unsafe extern "C" fn kore_read_file(path: *const c_char) -> *mut KoreBlock {
    ffi_guard("kore_read_file", std::ptr::null_mut(), || {
    let path = match ptr_to_str(path) {
        Some(p) => p,
        None => { set_error("kore_read_file: null path"); return std::ptr::null_mut(); }
    };
    match kore_store::reader::KoreReader::read_file(std::path::Path::new(path)) {
        Ok(block)  => Box::into_raw(Box::new(KoreBlock { inner: block })),
        Err(e)     => { set_error(e.to_string()); std::ptr::null_mut() }
    }
    })
}

/// Write a DataBlock to bytes in memory.
/// Returns a malloc'd byte buffer; caller must free with kore_free_bytes().
/// Sets *out_len to the number of bytes written.
#[no_mangle]
pub unsafe extern "C" fn kore_write_bytes(
    block: *const KoreBlock,
    out_len: *mut usize,
) -> *mut u8 {
    ffi_guard("kore_write_bytes", std::ptr::null_mut(), || {
    let block = match block.as_ref() {
        Some(b) => &b.inner,
        None    => { set_error("kore_write_bytes: null block"); return std::ptr::null_mut(); }
    };
    let bytes = kore_store::KoreWriter::to_bytes(block);
    let len = bytes.len();
    if !out_len.is_null() { *out_len = len; }
    let mut v = bytes.into_boxed_slice();
    let ptr = v.as_mut_ptr();
    std::mem::forget(v);
    ptr
    })
}

/// Read a DataBlock from a byte buffer.
/// Returns NULL on error. Caller must free with kore_block_free().
#[no_mangle]
pub unsafe extern "C" fn kore_read_bytes(
    data: *const u8,
    len: usize,
) -> *mut KoreBlock {
    ffi_guard("kore_read_bytes", std::ptr::null_mut(), || {
    if data.is_null() { set_error("kore_read_bytes: null data"); return std::ptr::null_mut(); }
    let slice = std::slice::from_raw_parts(data, len);
    match kore_store::reader::KoreReader::from_bytes(slice) {
        Ok(block)  => Box::into_raw(Box::new(KoreBlock { inner: block })),
        Err(e)     => { set_error(e.to_string()); std::ptr::null_mut() }
    }
    })
}

/// Encrypt bytes with AES-256-GCM (PBKDF2 key). Returns a buffer to free with kore_free_bytes.
#[no_mangle]
pub unsafe extern "C" fn kore_encrypt_bytes(
    password: *const u8, pw_len: usize,
    data: *const u8, len: usize,
    out_len: *mut usize,
) -> *mut u8 {
    ffi_guard("kore_encrypt_bytes", std::ptr::null_mut(), || {
    if password.is_null() || data.is_null() || out_len.is_null() {
        set_error("kore_encrypt_bytes: null argument");
        return std::ptr::null_mut();
    }
    let r = kore_store::KoreWriter::encrypt_blob(
        std::slice::from_raw_parts(data, len),
        std::slice::from_raw_parts(password, pw_len));
    leak_result(r.map_err(|e| e.to_string()), out_len)
    })
}

/// Decrypt a buffer produced by kore_encrypt_bytes. Returns NULL on wrong password or corrupt data.
#[no_mangle]
pub unsafe extern "C" fn kore_decrypt_bytes(
    password: *const u8, pw_len: usize,
    data: *const u8, len: usize,
    out_len: *mut usize,
) -> *mut u8 {
    ffi_guard("kore_decrypt_bytes", std::ptr::null_mut(), || {
    if password.is_null() || data.is_null() || out_len.is_null() {
        set_error("kore_decrypt_bytes: null argument");
        return std::ptr::null_mut();
    }
    let r = kore_store::reader::KoreReader::decrypt_blob(
        std::slice::from_raw_parts(data, len),
        std::slice::from_raw_parts(password, pw_len));
    leak_result(r.map_err(|e| e.to_string()), out_len)
    })
}

unsafe fn leak_result(r: Result<Vec<u8>, String>, out_len: *mut usize) -> *mut u8 {
    match r {
        Ok(v) => {
            let mut b = v.into_boxed_slice();
            *out_len = b.len();
            let p = b.as_mut_ptr();
            std::mem::forget(b);
            p
        }
        Err(e) => { set_error(e); std::ptr::null_mut() }
    }
}

/// Append `entry` (a complete .kore file) as a new version to a version log.
/// `existing` may be NULL (new log), a log, or a plain .kore file. Timestamps must increase.
/// Returns a buffer to free with kore_free_bytes, or NULL on error.
#[no_mangle]
pub unsafe extern "C" fn kore_version_append(
    existing: *const u8, existing_len: usize,
    entry: *const u8, entry_len: usize,
    timestamp: u64,
    out_len: *mut usize,
) -> *mut u8 {
    ffi_guard("kore_version_append", std::ptr::null_mut(), || {
    if entry.is_null() || out_len.is_null() {
        set_error("kore_version_append: null argument");
        return std::ptr::null_mut();
    }
    let ex = if existing.is_null() { None } else { Some(std::slice::from_raw_parts(existing, existing_len)) };
    let r = kore_store::versioned::append_raw(ex, std::slice::from_raw_parts(entry, entry_len), timestamp);
    leak_result(r.map_err(|e| e.to_string()), out_len)
    })
}

/// Copy out the newest version with timestamp <= `target`. Free with kore_free_bytes.
#[no_mangle]
pub unsafe extern "C" fn kore_version_select(
    data: *const u8, len: usize, target: u64, out_len: *mut usize,
) -> *mut u8 {
    ffi_guard("kore_version_select", std::ptr::null_mut(), || {
    if data.is_null() || out_len.is_null() {
        set_error("kore_version_select: null argument");
        return std::ptr::null_mut();
    }
    let r = kore_store::versioned::select_raw(std::slice::from_raw_parts(data, len), target);
    leak_result(r.map(|b| b.to_vec()).map_err(|e| e.to_string()), out_len)
    })
}

/// Read only the named columns (in the given order) from a byte buffer; other columns are skipped
/// without being decompressed. Returns NULL on error (including an unknown column name).
#[no_mangle]
pub unsafe extern "C" fn kore_read_bytes_columns(
    data: *const u8,
    len: usize,
    names: *const *const c_char,
    n_names: usize,
) -> *mut KoreBlock {
    ffi_guard("kore_read_bytes_columns", std::ptr::null_mut(), || {
    if data.is_null() || (names.is_null() && n_names > 0) {
        set_error("kore_read_bytes_columns: null argument");
        return std::ptr::null_mut();
    }
    let mut wanted: Vec<&str> = Vec::with_capacity(n_names);
    for i in 0..n_names {
        match ptr_to_str(*names.add(i)) {
            Some(s) => wanted.push(s),
            None => { set_error("kore_read_bytes_columns: invalid column name"); return std::ptr::null_mut(); }
        }
    }
    let slice = std::slice::from_raw_parts(data, len);
    match kore_store::reader::KoreReader::from_bytes_columns(slice, &wanted) {
        Ok(block) => Box::into_raw(Box::new(KoreBlock { inner: block })),
        Err(e)    => { set_error(e.to_string()); std::ptr::null_mut() }
    }
    })
}

// ── Row groups (opt-in container with per-group min/max) ──────────────────────

unsafe fn rg_range(col: *const c_char, lo: f64, hi: f64, flags: u32) -> Option<kore_store::rowgroups::Range> {
    Some(kore_store::rowgroups::Range {
        column: ptr_to_str(col)?.to_string(),
        min: if flags & 1 != 0 { Some(lo) } else { None },
        max: if flags & 2 != 0 { Some(hi) } else { None },
    })
}

/// Serialise a block as a row-group container of at most `group_rows` rows per group.
/// Free the result with kore_free_bytes.
#[no_mangle]
pub unsafe extern "C" fn kore_write_bytes_groups(
    block: *const KoreBlock, group_rows: u64, out_len: *mut usize,
) -> *mut u8 {
    ffi_guard("kore_write_bytes_groups", std::ptr::null_mut(), || {
    let Some(b) = block.as_ref() else { set_error("kore_write_bytes_groups: null block"); return std::ptr::null_mut() };
    if out_len.is_null() { set_error("kore_write_bytes_groups: null out_len"); return std::ptr::null_mut(); }
    leak_result(kore_store::rowgroups::write(&b.inner, group_rows as usize).map_err(|e| e.to_string()), out_len)
    })
}

/// Serialise a block as a raw canonical kore-3 payload (kore-store version-3 container, every column
/// choosing its own transform and stage). The caller wraps it in the KORE2 envelope. Dictionary-held
/// string columns are written as plain strings (the payload's dictionary transform keeps them compact).
/// `stage` is the compression stage of every column: 0 none, 1 lz4, 2 hz, 3 zstd, 255 = each column
/// chooses (slowest, smallest). The transform is always chosen per column.
/// Free the result with kore_free_bytes.
#[no_mangle]
pub unsafe extern "C" fn kore_write_kore3_payload(
    block: *const KoreBlock, stage: u32, out_len: *mut usize,
) -> *mut u8 {
    ffi_guard("kore_write_kore3_payload", std::ptr::null_mut(), || {
    let Some(b) = block.as_ref() else { set_error("kore_write_kore3_payload: null block"); return std::ptr::null_mut() };
    if out_len.is_null() { set_error("kore_write_kore3_payload: null out_len"); return std::ptr::null_mut(); }
    use kore_store::codec::{ColumnCodec, Stage, Transform, WriteOptions};
    let st = match stage {
        0 => Stage::None, 1 => Stage::Lz4, 2 => Stage::Hz, 3 => Stage::Zstd, 255 => Stage::Auto,
        _ => { set_error(format!("kore_write_kore3_payload: unknown stage {stage}")); return std::ptr::null_mut(); }
    };
    let opts = WriteOptions { default: ColumnCodec::new(Transform::Auto, st), columns: vec![] };
    leak_result(
        kore_store::canonical::write_raw(&b.inner, &opts).map_err(|e| e.to_string()),
        out_len)
    })
}

/// Fast canonical writer (kore-3 envelope): `compat` 0 = `write_table` (may use the bit-packed transforms
/// 7-9), nonzero = `write_table_compat` (transforms 0-4 only, every kore-3 reader decodes it).
/// Free the result with kore_free_bytes.
#[no_mangle]
pub unsafe extern "C" fn kore_write_table(
    block: *const KoreBlock, compat: u32, out_len: *mut usize,
) -> *mut u8 {
    ffi_guard("kore_write_table", std::ptr::null_mut(), || {
    let Some(b) = block.as_ref() else { set_error("kore_write_table: null block"); return std::ptr::null_mut() };
    if out_len.is_null() { set_error("kore_write_table: null out_len"); return std::ptr::null_mut(); }
    let r = if compat != 0 { kore_store::canonical::write_table_compat(&b.inner) }
            else { kore_store::canonical::write_table(&b.inner) };
    leak_result(r.map_err(|e| e.to_string()), out_len)
    })
}

// Column-wise writer: every column is encoded on its own (from any thread, in any order), then the parts are put
// together in table order. Same bytes as kore_write_table.

/// Encoded columns of a kore-3 table (see `kore_encode_block`).
pub struct KoreEncoded {
    parts: Vec<kore_store::v3::Part>,
    rows: usize,
}

fn encoded(r: Result<Vec<kore_store::v3::Part>, String>, rows: usize) -> *mut KoreEncoded {
    match r {
        Ok(parts) => Box::into_raw(Box::new(KoreEncoded { parts, rows })),
        Err(e) => { set_error(e); std::ptr::null_mut() }
    }
}

/// Encode all columns of a block (`compat` as in kore_write_table). NULL on error. Free with kore_encoded_free.
#[no_mangle]
pub unsafe extern "C" fn kore_encode_block(block: *const KoreBlock, compat: u32) -> *mut KoreEncoded {
    ffi_guard("kore_encode_block", std::ptr::null_mut(), || {
    let Some(b) = block.as_ref() else { set_error("kore_encode_block: null block"); return std::ptr::null_mut() };
    encoded(kore_store::canonical::encode_table_parts(&b.inner, compat != 0).map_err(|e| e.to_string()), b.inner.num_rows)
    })
}

/// Encode one string column straight from Arrow-layout buffers (arguments as in kore_block_add_str_arrow), without
/// copying it first. NULL on error: offsets that are not ascending or outside `bytes`, invalid UTF-8 (also under a
/// null row).
#[no_mangle]
pub unsafe extern "C" fn kore_encode_str_arrow(
    name: *const c_char, offsets: *const u32, bytes: *const u8, bytes_len: u64,
    bitmap: *const u8, offset: u64, len: u64, compat: u32,
) -> *mut KoreEncoded {
    ffi_guard("kore_encode_str_arrow", std::ptr::null_mut(), || {
    if offsets.is_null() { set_error("kore_encode_str_arrow: null argument"); return std::ptr::null_mut(); }
    let Some(name) = col_name_arg(name) else { set_error("invalid column name"); return std::ptr::null_mut() };
    let (n, off) = (len as usize, offset as usize);
    let offs = std::slice::from_raw_parts(offsets.add(off), n + 1);
    let data: &[u8] = if bytes.is_null() { &[] } else { std::slice::from_raw_parts(bytes, bytes_len as usize) };
    let valid = if bitmap.is_null() { None } else { Some((std::slice::from_raw_parts(bitmap, (off + n).div_ceil(8)), off)) };
    encoded(kore_store::strrows::StrView::arrow(offs, data, valid)
        .and_then(|v| kore_store::canonical::encode_str_part(&name, &v, compat != 0)).map(|p| vec![p]).map_err(|e| e.to_string()), n)
    })
}

/// Encode one string column without nulls given as `len` values separated by single NUL bytes. NULL on error, also
/// when a value contains a NUL itself (the separator count is off).
#[no_mangle]
pub unsafe extern "C" fn kore_encode_str_nul(
    name: *const c_char, bytes: *const u8, bytes_len: u64, len: u64, compat: u32,
) -> *mut KoreEncoded {
    ffi_guard("kore_encode_str_nul", std::ptr::null_mut(), || {
    let Some(name) = col_name_arg(name) else { set_error("invalid column name"); return std::ptr::null_mut() };
    let data: &[u8] = if bytes.is_null() { &[] } else { std::slice::from_raw_parts(bytes, bytes_len as usize) };
    encoded(kore_store::strrows::StrView::nul_separated(data, len as usize)
        .and_then(|v| kore_store::canonical::encode_str_part(&name, &v, compat != 0)).map(|p| vec![p]).map_err(|e| e.to_string()), len as usize)
    })
}

/// The bytes of the file before the first payload, for the columns of `tables[0..count]` in that order. The file is
/// these bytes followed by the payloads (kore_encoded_payload) of the same columns. NULL on error (also when the row
/// counts differ). Free with kore_free_bytes.
#[no_mangle]
pub unsafe extern "C" fn kore_encoded_head(tables: *const *const KoreEncoded, count: usize, out_len: *mut usize) -> *mut u8 {
    ffi_guard("kore_encoded_head", std::ptr::null_mut(), || {
    if tables.is_null() || count == 0 || out_len.is_null() { set_error("kore_encoded_head: null argument"); return std::ptr::null_mut(); }
    let list = std::slice::from_raw_parts(tables, count);
    if list.iter().any(|p| p.is_null()) { set_error("kore_encoded_head: null table"); return std::ptr::null_mut(); }
    let rows = (*list[0]).rows;
    if list.iter().any(|&p| (*p).rows != rows) { set_error("columns have different row counts"); return std::ptr::null_mut(); }
    let parts: Vec<&kore_store::v3::Part> = list.iter().flat_map(|&p| (&(*p).parts).iter()).collect();
    leak_result(kore_store::canonical::table_head(&parts, rows).map_err(|e| e.to_string()), out_len)
    })
}

/// Address of the payload of column `idx`, owned by the table; `len_out` receives its size. NULL past the last column.
#[no_mangle]
pub unsafe extern "C" fn kore_encoded_payload(table: *const KoreEncoded, idx: usize, len_out: *mut u64) -> *const u8 {
    ffi_guard("kore_encoded_payload", std::ptr::null(), || {
    if table.is_null() || len_out.is_null() { set_error("kore_encoded_payload: null argument"); return std::ptr::null(); }
    let parts = &(*table).parts;
    let Some(p) = parts.get(idx) else { set_error("column index out of range"); return std::ptr::null() };
    *len_out = p.payload.len() as u64;
    p.payload.as_ptr()
    })
}

#[no_mangle]
pub unsafe extern "C" fn kore_encoded_free(ptr: *mut KoreEncoded) {
    ffi_guard("kore_encoded_free", (), || { if !ptr.is_null() { drop(Box::from_raw(ptr)); } })
}

/// Read any supported .kore file (canonical kore-3 with transforms 0-9, or a pre-canonical layout the
/// canonical reader supports). `names` NULL reads every column; otherwise only the `n_names` named
/// columns, in that order. Returns NULL on error (unknown column included).
#[no_mangle]
pub unsafe extern "C" fn kore_read_table(
    data: *const u8, len: usize, names: *const *const c_char, n_names: usize,
) -> *mut KoreBlock {
    ffi_guard("kore_read_table", std::ptr::null_mut(), || {
    if data.is_null() || (names.is_null() && n_names > 0) { set_error("kore_read_table: null argument"); return std::ptr::null_mut(); }
    let mut wanted: Vec<&str> = Vec::with_capacity(n_names);
    if !names.is_null() {
        for i in 0..n_names {
            match ptr_to_str(*names.add(i)) {
                Some(s) => wanted.push(s),
                None => { set_error("kore_read_table: invalid column name"); return std::ptr::null_mut(); }
            }
        }
    }
    let slice = std::slice::from_raw_parts(data, len);
    let cols = if names.is_null() { None } else { Some(wanted.as_slice()) };
    match kore_store::canonical::read_table(slice, cols) {
        Ok(block) => Box::into_raw(Box::new(KoreBlock { inner: block })),
        Err(e) => { set_error(e.to_string()); std::ptr::null_mut() }
    }
    })
}

/// A table decoded into Arrow-layout buffers (see `kore_arrow_read`).
pub struct KoreArrowTable {
    inner: arrow_read::ArrowTable,
}

/// Decode a kore-3 file straight into Arrow-layout buffers (one data buffer per string column, no allocation per
/// row). `names` as in kore_read_table. `flags` bit 0: string columns stored with a dictionary come back as codes
/// (kind 4). Returns NULL on error, also for files this reader does not handle (other layouts, legacy dictionary
/// columns, over 2 GiB of text in a column): use kore_read_table then. Free with kore_arrow_free.
#[no_mangle]
pub unsafe extern "C" fn kore_arrow_read(
    data: *const u8, len: usize, names: *const *const c_char, n_names: usize, flags: u32,
) -> *mut KoreArrowTable {
    ffi_guard("kore_arrow_read", std::ptr::null_mut(), || {
    if data.is_null() || (names.is_null() && n_names > 0) { set_error("kore_arrow_read: null argument"); return std::ptr::null_mut(); }
    let mut wanted: Vec<&str> = Vec::with_capacity(n_names);
    if !names.is_null() {
        for i in 0..n_names {
            match ptr_to_str(*names.add(i)) {
                Some(s) => wanted.push(s),
                None => { set_error("kore_arrow_read: invalid column name"); return std::ptr::null_mut(); }
            }
        }
    }
    let cols = if names.is_null() { None } else { Some(wanted.as_slice()) };
    match arrow_read::read(std::slice::from_raw_parts(data, len), cols, flags & 1 != 0) {
        Ok(t) => Box::into_raw(Box::new(KoreArrowTable { inner: t })),
        Err(e) => { set_error(e); std::ptr::null_mut() }
    }
    })
}

/// Free a table of kore_arrow_read / kore_arrow_take and every buffer it still owns.
#[no_mangle]
pub unsafe extern "C" fn kore_arrow_free(ptr: *mut KoreArrowTable) {
    ffi_guard("kore_arrow_free", (), || { if !ptr.is_null() { drop(Box::from_raw(ptr)); } })
}

/// Column count of the table (-1 on error); `rows_out` receives the row count.
#[no_mangle]
pub unsafe extern "C" fn kore_arrow_shape(ptr: *const KoreArrowTable, rows_out: *mut u64) -> i64 {
    ffi_guard("kore_arrow_shape", -1, || {
    if ptr.is_null() { set_error("kore_arrow_shape: null argument"); return -1; }
    let t = &(*ptr).inner;
    if !rows_out.is_null() { *rows_out = t.rows as u64; }
    t.columns.len() as i64
    })
}

/// Move the first column out into a table of its own, so that its buffers can outlive the others. NULL when no
/// column is left.
#[no_mangle]
pub unsafe extern "C" fn kore_arrow_take(ptr: *mut KoreArrowTable) -> *mut KoreArrowTable {
    ffi_guard("kore_arrow_take", std::ptr::null_mut(), || {
    if ptr.is_null() { set_error("kore_arrow_take: null argument"); return std::ptr::null_mut(); }
    let t = &mut (*ptr).inner;
    if t.columns.is_empty() { set_error("kore_arrow_take: no column left"); return std::ptr::null_mut(); }
    let col = t.columns.remove(0);
    Box::into_raw(Box::new(KoreArrowTable { inner: arrow_read::ArrowTable { rows: t.rows, columns: vec![col] } }))
    })
}

/// Name, buffer addresses and byte sizes of column `idx`; everything stays owned by the table. `buffers_out` and
/// `sizes_out` need room for 4 entries: validity bitmap (NULL = no nulls), offsets (rows + 1 i32 entries, strings
/// only), values or string bytes, codes (kind 4 only). Returns the kind: 0 i64, 1 f64, 2 bit-packed bool,
/// 3 string, 4 dictionary codes (one u32 per row, 0 = null, c = entry c - 1 of the dictionary in the offsets and
/// bytes entries); -1 on error.
#[no_mangle]
pub unsafe extern "C" fn kore_arrow_column(
    ptr: *const KoreArrowTable, idx: usize,
    name_out: *mut *const c_char, buffers_out: *mut *const u8, sizes_out: *mut u64, nulls_out: *mut u64,
) -> c_int {
    ffi_guard("kore_arrow_column", -1, || {
    if ptr.is_null() || buffers_out.is_null() || sizes_out.is_null() { set_error("kore_arrow_column: null argument"); return -1; }
    let table = &(*ptr).inner;
    let Some(c) = table.columns.get(idx) else { set_error("column index out of range"); return -1 };
    fn raw<T>(v: &[T]) -> (*const u8, u64) { (v.as_ptr() as *const u8, std::mem::size_of_val(v) as u64) }
    const NONE: (*const u8, u64) = (std::ptr::null(), 0);
    use arrow_read::Values;
    let (kind, b1, b2, b3) = match &c.values {
        Values::I64(v) => (0, NONE, raw(v), NONE),
        Values::F64(v) => (1, NONE, raw(v), NONE),
        Values::F64Bytes(v) => (1, NONE, raw(v), NONE),
        Values::Bool(v) => (2, NONE, raw(v), NONE),
        Values::Str { offsets, data, start } => (3, raw(offsets), raw(&data[*start..]), NONE),
        Values::Codes { codes, offsets, data } => (4, raw(offsets), raw(data), raw(codes)),
    };
    let b0 = c.validity.as_deref().map_or(NONE, raw);
    for (i, (p, n)) in [b0, b1, b2, b3].into_iter().enumerate() { *buffers_out.add(i) = p; *sizes_out.add(i) = n; }
    if !name_out.is_null() { *name_out = c.name.as_ptr(); }
    if !nulls_out.is_null() { *nulls_out = c.nulls; }
    kind
    })
}

/// Turn string column `idx` into a dictionary column in place when it has at most `max_distinct`
/// distinct values (and at least one non-null). Returns the dictionary length, 0 when the column was
/// left as it is (not a string column, too many distinct values, all null) and -1 on a bad index.
#[no_mangle]
pub unsafe extern "C" fn kore_block_dictify(ptr: *mut KoreBlock, idx: usize, max_distinct: u64) -> i64 {
    ffi_guard("kore_block_dictify", -1, || {
    let Some(b) = ptr.as_mut() else { set_error("kore_block_dictify: null block"); return -1 };
    let Some(col) = b.inner.columns.get_mut(idx) else { set_error("column index out of range"); return -1 };
    if let ColumnData::StrDict { dict, .. } = &col.data { return dict.len() as i64; }
    let ColumnData::Str(v) = &col.data else { return 0 };
    let n = v.len();
    match kore_core::dict::dict_encode(n, max_distinct as usize, |i| v[i].as_deref()) {
        Some(ColumnData::StrDict { codes, dict }) => {
            let k = dict.len() as i64;
            col.data = ColumnData::StrDict { codes, dict };
            k
        }
        _ => 0,
    }
    })
}

/// For a dictionary string column of any size returns 1 and writes the entry count and total dictionary
/// bytes; 0 for any other column; -1 if the index is out of range.
#[no_mangle]
pub unsafe extern "C" fn kore_block_strdict32_info(
    ptr: *const KoreBlock, idx: usize, dict_len_out: *mut u64, dict_bytes_out: *mut u64,
) -> c_int {
    ffi_guard("kore_block_strdict32_info", -1, || {
    let Some(col) = nth_column(ptr, idx) else { return -1 };
    match &col.data {
        ColumnData::StrDict { dict, .. } => {
            if !dict_len_out.is_null() { *dict_len_out = dict.len() as u64; }
            if !dict_bytes_out.is_null() { *dict_bytes_out = dict.iter().map(|s| s.len() as u64).sum(); }
            1
        }
        _ => 0,
    }
    })
}

/// Export a dictionary string column with 32-bit codes: `codes_out` one u32 per row (0 = null, c = entry
/// c - 1), `dict_offsets_out` dict_len + 1 entries, `dict_bytes_out` the concatenated entries. Size the
/// buffers with kore_block_strdict32_info. Returns the row count or -1.
#[no_mangle]
pub unsafe extern "C" fn kore_block_get_strdict32_v(
    ptr: *const KoreBlock, idx: usize,
    codes_out: *mut u32, dict_offsets_out: *mut u32, dict_bytes_out: *mut u8,
) -> i64 {
    ffi_guard("kore_block_get_strdict32_v", -1, || {
    let Some(col) = nth_column(ptr, idx) else { set_error("column index out of range"); return -1 };
    let ColumnData::StrDict { codes, dict } = &col.data else { set_error("column is not dictionary-encoded"); return -1 };
    if codes_out.is_null() || dict_offsets_out.is_null() { set_error("null output buffer"); return -1; }
    for (i, &c) in codes.iter().enumerate() { *codes_out.add(i) = if c == kore_core::DICT_NULL { 0 } else { c + 1 }; }
    let mut pos = 0usize;
    *dict_offsets_out = 0;
    for (i, s) in dict.iter().enumerate() {
        if pos + s.len() > u32::MAX as usize { set_error("dictionary exceeds 4 GiB"); return -1; }
        if !dict_bytes_out.is_null() { std::ptr::copy_nonoverlapping(s.as_ptr(), dict_bytes_out.add(pos), s.len()); }
        pos += s.len();
        *dict_offsets_out.add(i + 1) = pos as u32;
    }
    codes.len() as i64
    })
}

/// Add a string column given as a dictionary: `codes` one u32 per row (0 = null, c = entry c - 1) and
/// `dict_len + 1` offsets into `dict_bytes` (UTF-8). A code above `dict_len` is refused. The column is held
/// as plain strings (expanded in parallel when large).
#[no_mangle]
pub unsafe extern "C" fn kore_block_add_strdict32_v(
    ptr: *mut KoreBlock, name: *const c_char,
    codes: *const u32, len: u64,
    dict_offsets: *const u32, dict_bytes: *const u8, dict_bytes_len: u64, dict_len: u64,
) -> c_int {
    ffi_guard("kore_block_add_strdict32_v", -1, || {
    if ptr.is_null() || codes.is_null() || dict_offsets.is_null() { set_error("kore_block_add_strdict32_v: null argument"); return -1; }
    let Some(name) = col_name_arg(name) else { set_error("invalid column name"); return -1 };
    let offs = std::slice::from_raw_parts(dict_offsets, dict_len as usize + 1);
    let buf: &[u8] = if dict_bytes.is_null() { &[] } else { std::slice::from_raw_parts(dict_bytes, dict_bytes_len as usize) };
    let mut dict = Vec::with_capacity(dict_len as usize);
    for i in 0..dict_len as usize {
        let (a, b) = (offs[i] as usize, offs[i + 1] as usize);
        match buf.get(a..b).filter(|_| a <= b).map(std::str::from_utf8) {
            Some(Ok(s)) => dict.push(s.to_string()),
            Some(Err(_)) => { set_error("dictionary contains invalid UTF-8"); return -1; }
            None => { set_error("dictionary offsets out of range"); return -1; }
        }
    }
    let src = std::slice::from_raw_parts(codes, len as usize);
    if src.iter().any(|&c| c as u64 > dict_len) { set_error("string code out of dictionary range"); return -1; }
    // Held as plain strings (the writer picks its own dictionary); expanded in parallel for large columns.
    let one = |&c: &u32| if c == 0 { None } else { Some(dict[c as usize - 1].clone()) };
    let vals: Vec<Option<String>> = if src.len() >= 65_536 {
        use rayon::prelude::*;
        src.par_iter().map(one).collect()
    } else {
        src.iter().map(one).collect()
    };
    push_column(ptr, name, ColumnData::Str(vals), len as usize)
    })
}

/// Number of row groups in a container, or -1 if `data` is not one.
#[no_mangle]
pub unsafe extern "C" fn kore_rowgroup_count(data: *const u8, len: usize) -> i64 {
    ffi_guard("kore_rowgroup_count", -1, || {
    if data.is_null() { return -1; }
    match kore_store::rowgroups::index(std::slice::from_raw_parts(data, len)) {
        Ok(i) => i.groups.len() as i64,
        Err(e) => { set_error(e.to_string()); -1 }
    }
    })
}

/// Number of groups that may contain values of `col` inside [lo, hi] (flags: bit0 = lo set, bit1 = hi set).
#[no_mangle]
pub unsafe extern "C" fn kore_rowgroup_matching(
    data: *const u8, len: usize, col: *const c_char, lo: f64, hi: f64, flags: u32,
) -> i64 {
    ffi_guard("kore_rowgroup_matching", -1, || {
    if data.is_null() { return -1; }
    let Some(range) = rg_range(col, lo, hi, flags) else { set_error("invalid column name"); return -1 };
    let idx = match kore_store::rowgroups::index(std::slice::from_raw_parts(data, len)) {
        Ok(i) => i, Err(e) => { set_error(e.to_string()); return -1; }
    };
    match kore_store::rowgroups::matching_groups(&idx, &range) {
        Ok(g) => g.len() as i64,
        Err(e) => { set_error(e.to_string()); -1 }
    }
    })
}

/// Read a row-group container, skipping groups whose min/max cannot match [lo, hi] on `col`.
/// `names` may be NULL (all columns). Rows in surviving groups are NOT filtered individually.
#[no_mangle]
pub unsafe extern "C" fn kore_read_bytes_where(
    data: *const u8, len: usize,
    names: *const *const c_char, n_names: usize,
    col: *const c_char, lo: f64, hi: f64, flags: u32,
) -> *mut KoreBlock {
    ffi_guard("kore_read_bytes_where", std::ptr::null_mut(), || {
    if data.is_null() { set_error("kore_read_bytes_where: null data"); return std::ptr::null_mut(); }
    let Some(range) = rg_range(col, lo, hi, flags) else { set_error("invalid column name"); return std::ptr::null_mut() };
    let mut wanted: Vec<&str> = Vec::new();
    if !names.is_null() {
        for i in 0..n_names {
            match ptr_to_str(*names.add(i)) {
                Some(s) => wanted.push(s),
                None => { set_error("invalid column name"); return std::ptr::null_mut(); }
            }
        }
    }
    let cols = if names.is_null() { None } else { Some(wanted.as_slice()) };
    let bytes = std::slice::from_raw_parts(data, len);
    // a file without row groups is one big group: nothing to prune, return it whole
    let result = if kore_store::rowgroups::is_row_group_file(bytes) {
        kore_store::rowgroups::read(bytes, cols, Some(&range))
    } else {
        match cols {
            Some(c) => kore_store::reader::KoreReader::from_bytes_columns(bytes, c),
            None => kore_store::reader::KoreReader::from_bytes(bytes),
        }
    };
    match result {
        Ok(block) => Box::into_raw(Box::new(KoreBlock { inner: block })),
        Err(e) => { set_error(e.to_string()); std::ptr::null_mut() }
    }
    })
}

/// Free a byte buffer returned by kore_write_bytes.
#[no_mangle]
pub unsafe extern "C" fn kore_free_bytes(ptr: *mut u8, len: usize) {
    ffi_guard("kore_free_bytes", (), || {
    if !ptr.is_null() {
        drop(Vec::from_raw_parts(ptr, len, len));
    }
    })
}

/// Compute CRC32 checksum of a byte buffer.
#[no_mangle]
pub unsafe extern "C" fn kore_crc32(data: *const u8, len: usize) -> u32 {
    ffi_guard("kore_crc32", 0, || {
    if data.is_null() { return 0; }
    let slice = std::slice::from_raw_parts(data, len);
    // Slice-by-16 table CRC (kore-store), same ISO-HDLC checksum as
    // zlib.crc32. The old bit-at-a-time loop was ~50x slower.
    kore_store::compress::crc32(slice)
    })
}

/// Get column name by index from a DataBlock.
/// Returns NULL if index out of range. Caller must free with kore_free_string().
#[no_mangle]
pub unsafe extern "C" fn kore_block_col_name(
    block: *const KoreBlock,
    idx: usize,
) -> *mut c_char {
    ffi_guard("kore_block_col_name", std::ptr::null_mut(), || {
    let block = match block.as_ref() { Some(b) => b, None => return std::ptr::null_mut() };
    match block.inner.columns.get(idx) {
        Some(col) => CString::new(col.name.clone()).map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut()),
        None      => std::ptr::null_mut(),
    }
    })
}

// ── Nullable column import/export (explicit validity, NaN stays NaN) ───────────
//
// `validity` is one byte per row (1 = valid, 0 = null) or NULL when every row is valid.
// Strings are passed as `len + 1` byte offsets into one UTF-8 buffer.

#[inline]
unsafe fn is_valid(validity: *const u8, i: usize) -> bool {
    validity.is_null() || *validity.add(i) != 0
}

unsafe fn col_name_arg(name: *const c_char) -> Option<String> {
    if name.is_null() { return None; }
    CStr::from_ptr(name).to_str().ok().map(|s| s.to_string())
}

unsafe fn push_column(ptr: *mut KoreBlock, name: String, data: ColumnData, rows: usize) -> c_int {
    (*ptr).inner.columns.push(Column { name, data });
    (*ptr).inner.num_rows = rows;
    0
}

/// Add an f64 column; a zero byte in `validity` marks null, NaN values are kept as NaN.
#[no_mangle]
pub unsafe extern "C" fn kore_block_add_f64_v(
    ptr: *mut KoreBlock, name: *const c_char,
    data: *const c_double, validity: *const u8, len: u64,
) -> c_int {
    ffi_guard("kore_block_add_f64_v", -1, || {
    if ptr.is_null() || data.is_null() { set_error("kore_block_add_f64_v: null argument"); return -1; }
    let Some(name) = col_name_arg(name) else { set_error("invalid column name"); return -1 };
    let v = std::slice::from_raw_parts(data, len as usize);
    let vals = v.iter().enumerate().map(|(i, &x)| if is_valid(validity, i) { Some(x) } else { None }).collect();
    push_column(ptr, name, ColumnData::Float64(vals), len as usize)
    })
}

/// Add an i64 column with explicit validity (i64::MIN is an ordinary value here).
#[no_mangle]
pub unsafe extern "C" fn kore_block_add_i64_v(
    ptr: *mut KoreBlock, name: *const c_char,
    data: *const c_longlong, validity: *const u8, len: u64,
) -> c_int {
    ffi_guard("kore_block_add_i64_v", -1, || {
    if ptr.is_null() || data.is_null() { set_error("kore_block_add_i64_v: null argument"); return -1; }
    let Some(name) = col_name_arg(name) else { set_error("invalid column name"); return -1 };
    let v = std::slice::from_raw_parts(data, len as usize);
    let vals = v.iter().enumerate().map(|(i, &x)| if is_valid(validity, i) { Some(x) } else { None }).collect();
    push_column(ptr, name, ColumnData::Int64(vals), len as usize)
    })
}

/// Add a bool column; `data` holds one byte per row (0 or 1).
#[no_mangle]
pub unsafe extern "C" fn kore_block_add_bool_v(
    ptr: *mut KoreBlock, name: *const c_char,
    data: *const u8, validity: *const u8, len: u64,
) -> c_int {
    ffi_guard("kore_block_add_bool_v", -1, || {
    if ptr.is_null() || data.is_null() { set_error("kore_block_add_bool_v: null argument"); return -1; }
    let Some(name) = col_name_arg(name) else { set_error("invalid column name"); return -1 };
    let v = std::slice::from_raw_parts(data, len as usize);
    let vals = v.iter().enumerate().map(|(i, &x)| if is_valid(validity, i) { Some(x != 0) } else { None }).collect();
    push_column(ptr, name, ColumnData::Bool(vals), len as usize)
    })
}

/// Add a string column from `len + 1` offsets into `bytes` (UTF-8). Null rows ignore their bytes.
#[no_mangle]
pub unsafe extern "C" fn kore_block_add_str_v(
    ptr: *mut KoreBlock, name: *const c_char,
    offsets: *const u32, bytes: *const u8, bytes_len: u64,
    validity: *const u8, len: u64,
) -> c_int {
    ffi_guard("kore_block_add_str_v", -1, || {
    if ptr.is_null() || offsets.is_null() { set_error("kore_block_add_str_v: null argument"); return -1; }
    let Some(name) = col_name_arg(name) else { set_error("invalid column name"); return -1 };
    let n = len as usize;
    let offs = std::slice::from_raw_parts(offsets, n + 1);
    let buf: &[u8] = if bytes.is_null() { &[] } else { std::slice::from_raw_parts(bytes, bytes_len as usize) };
    let mut vals = Vec::with_capacity(n);
    for i in 0..n {
        if !is_valid(validity, i) { vals.push(None); continue; }
        let (a, b) = (offs[i] as usize, offs[i + 1] as usize);
        match buf.get(a..b).filter(|_| a <= b).map(std::str::from_utf8) {
            Some(Ok(s)) => vals.push(Some(s.to_string())),
            Some(Err(_)) => { set_error("string column contains invalid UTF-8"); return -1; }
            None => { set_error("string offsets out of range"); return -1; }
        }
    }
    push_column(ptr, name, ColumnData::Str(vals), n)
    })
}

unsafe fn nth_column<'a>(ptr: *const KoreBlock, idx: usize) -> Option<&'a Column> {
    ptr.as_ref()?.inner.columns.get(idx)
}

unsafe fn write_validity<T>(vals: &[Option<T>], validity_out: *mut u8) {
    if validity_out.is_null() { return; }
    for (i, v) in vals.iter().enumerate() { *validity_out.add(i) = v.is_some() as u8; }
}

/// Copy an f64 column (by index) and its validity. Null slots hold NaN in `out`. Returns row count or -1.
#[no_mangle]
pub unsafe extern "C" fn kore_block_get_f64_v(
    ptr: *const KoreBlock, idx: usize, out: *mut c_double, validity_out: *mut u8, maxlen: u64,
) -> i64 {
    ffi_guard("kore_block_get_f64_v", -1, || {
    let Some(col) = nth_column(ptr, idx) else { set_error("column index out of range"); return -1 };
    let ColumnData::Float64(v) = &col.data else { set_error("column is not f64"); return -1 };
    if out.is_null() || (v.len() as u64) > maxlen { set_error("output buffer too small"); return -1; }
    for (i, x) in v.iter().enumerate() { *out.add(i) = x.unwrap_or(f64::NAN); }
    write_validity(v, validity_out);
    v.len() as i64
    })
}

/// Copy an i64 column (by index) and its validity. Null slots hold 0. Returns row count or -1.
#[no_mangle]
pub unsafe extern "C" fn kore_block_get_i64_v(
    ptr: *const KoreBlock, idx: usize, out: *mut c_longlong, validity_out: *mut u8, maxlen: u64,
) -> i64 {
    ffi_guard("kore_block_get_i64_v", -1, || {
    let Some(col) = nth_column(ptr, idx) else { set_error("column index out of range"); return -1 };
    let ColumnData::Int64(v) = &col.data else { set_error("column is not i64"); return -1 };
    if out.is_null() || (v.len() as u64) > maxlen { set_error("output buffer too small"); return -1; }
    for (i, x) in v.iter().enumerate() { *out.add(i) = x.unwrap_or(0); }
    write_validity(v, validity_out);
    v.len() as i64
    })
}

/// Copy a bool column (by index) as bytes 0/1 and its validity. Returns row count or -1.
#[no_mangle]
pub unsafe extern "C" fn kore_block_get_bool_v(
    ptr: *const KoreBlock, idx: usize, out: *mut u8, validity_out: *mut u8, maxlen: u64,
) -> i64 {
    ffi_guard("kore_block_get_bool_v", -1, || {
    let Some(col) = nth_column(ptr, idx) else { set_error("column index out of range"); return -1 };
    let ColumnData::Bool(v) = &col.data else { set_error("column is not bool"); return -1 };
    if out.is_null() || (v.len() as u64) > maxlen { set_error("output buffer too small"); return -1; }
    for (i, x) in v.iter().enumerate() { *out.add(i) = x.unwrap_or(false) as u8; }
    write_validity(v, validity_out);
    v.len() as i64
    })
}

fn str_at(data: &ColumnData, i: usize) -> Option<&str> {
    match data {
        ColumnData::Str(v) => v.get(i).and_then(|o| o.as_deref()),
        ColumnData::StrDict { codes, dict } => codes.get(i)
            .and_then(|&c| if c == kore_core::DICT_NULL { None } else { dict.get(c as usize).map(|s| s.as_str()) }),
        _ => None,
    }
}

fn str_rows(data: &ColumnData) -> Option<usize> {
    match data {
        ColumnData::Str(v) => Some(v.len()),
        ColumnData::StrDict { codes, .. } => Some(codes.len()),
        _ => None,
    }
}

/// Total UTF-8 bytes of a string (or string-dict) column, or -1 if it is not a string column.
#[no_mangle]
pub unsafe extern "C" fn kore_block_str_bytes(ptr: *const KoreBlock, idx: usize) -> i64 {
    ffi_guard("kore_block_str_bytes", -1, || {
    let Some(col) = nth_column(ptr, idx) else { return -1 };
    let Some(n) = str_rows(&col.data) else { return -1 };
    (0..n).map(|i| str_at(&col.data, i).map_or(0, |s| s.len() as i64)).sum()
    })
}

/// Export a string column: `offsets_out` gets rows + 1 entries, `bytes_out` the concatenated UTF-8
/// (size it with kore_block_str_bytes), `validity_out` one byte per row. Returns row count or -1.
#[no_mangle]
pub unsafe extern "C" fn kore_block_get_str_v(
    ptr: *const KoreBlock, idx: usize,
    offsets_out: *mut u32, bytes_out: *mut u8, bytes_cap: u64, validity_out: *mut u8,
) -> i64 {
    ffi_guard("kore_block_get_str_v", -1, || {
    let Some(col) = nth_column(ptr, idx) else { set_error("column index out of range"); return -1 };
    let Some(n) = str_rows(&col.data) else { set_error("column is not a string column"); return -1 };
    if offsets_out.is_null() { set_error("null offsets buffer"); return -1; }
    let mut pos: usize = 0;
    *offsets_out = 0;
    for i in 0..n {
        let s = str_at(&col.data, i);
        if let Some(s) = s {
            if pos + s.len() > bytes_cap as usize || pos + s.len() > u32::MAX as usize {
                set_error("string buffer too small or column exceeds 4 GiB");
                return -1;
            }
            if !bytes_out.is_null() { std::ptr::copy_nonoverlapping(s.as_ptr(), bytes_out.add(pos), s.len()); }
            pos += s.len();
        }
        if !validity_out.is_null() { *validity_out.add(i) = s.is_some() as u8; }
        *offsets_out.add(i + 1) = pos as u32;
    }
    n as i64
    })
}

// ── Arrow-layout bulk export / import (additive; one call per column, no per-row FFI) ──────────
//
// Validity is an Arrow bitmap: LSB first, bit set = valid, `(rows + 7) / 8` bytes. It is only written when
// the column has a null (the null count is returned either way), so callers may pass a zeroed buffer or NULL.

#[inline]
fn set_bit(bits: &mut [u8], i: usize) { bits[i >> 3] |= 1 << (i & 7); }

#[inline]
fn get_bit(bits: *const u8, i: usize) -> bool { unsafe { *bits.add(i >> 3) & (1 << (i & 7)) != 0 } }

fn fill_bitmap<T>(vals: &[Option<T>], out: *mut u8, cap: u64) -> Result<(), &'static str> {
    let need = (vals.len() + 7) / 8;
    if out.is_null() { return Ok(()); }
    if (cap as usize) < need { return Err("validity buffer too small"); }
    let bits = unsafe { std::slice::from_raw_parts_mut(out, need) };
    bits.iter_mut().for_each(|b| *b = 0);
    for (i, v) in vals.iter().enumerate() { if v.is_some() { set_bit(bits, i); } }
    Ok(())
}

/// Export a fixed-width column in Arrow layout: i64 and f64 as one 8-byte value per row (null slots hold 0 / NaN),
/// bool as bit-packed values. `values_cap` / `bitmap_cap` are byte capacities (8 x rows, 8 x rows, (rows + 7) / 8 for
/// the values; (rows + 7) / 8 for the bitmap). `bitmap_out` may be NULL; `nulls_out` receives the null count.
/// Returns the row count or -1.
#[no_mangle]
pub unsafe extern "C" fn kore_block_export_fixed(
    ptr: *const KoreBlock, idx: usize,
    values_out: *mut u8, values_cap: u64, bitmap_out: *mut u8, bitmap_cap: u64, nulls_out: *mut u64,
) -> i64 {
    ffi_guard("kore_block_export_fixed", -1, || {
    let Some(col) = nth_column(ptr, idx) else { set_error("column index out of range"); return -1 };
    if values_out.is_null() { set_error("null values buffer"); return -1; }
    let (n, nulls) = match &col.data {
        ColumnData::Int64(v) => {
            if (values_cap as usize) < v.len() * 8 { set_error("values buffer too small"); return -1; }
            let out = std::slice::from_raw_parts_mut(values_out as *mut i64, v.len());
            let mut nulls = 0u64;
            for (o, x) in out.iter_mut().zip(v) { match x { Some(x) => *o = *x, None => { *o = 0; nulls += 1; } } }
            if nulls > 0 { if let Err(e) = fill_bitmap(v, bitmap_out, bitmap_cap) { set_error(e); return -1; } }
            (v.len(), nulls)
        }
        ColumnData::Float64(v) => {
            if (values_cap as usize) < v.len() * 8 { set_error("values buffer too small"); return -1; }
            let out = std::slice::from_raw_parts_mut(values_out as *mut f64, v.len());
            let mut nulls = 0u64;
            for (o, x) in out.iter_mut().zip(v) { match x { Some(x) => *o = *x, None => { *o = f64::NAN; nulls += 1; } } }
            if nulls > 0 { if let Err(e) = fill_bitmap(v, bitmap_out, bitmap_cap) { set_error(e); return -1; } }
            (v.len(), nulls)
        }
        ColumnData::Bool(v) => {
            let need = (v.len() + 7) / 8;
            if (values_cap as usize) < need { set_error("values buffer too small"); return -1; }
            let bits = std::slice::from_raw_parts_mut(values_out, need);
            bits.iter_mut().for_each(|b| *b = 0);
            let mut nulls = 0u64;
            for (i, x) in v.iter().enumerate() { match x { Some(true) => set_bit(bits, i), Some(false) => {}, None => nulls += 1 } }
            if nulls > 0 { if let Err(e) = fill_bitmap(v, bitmap_out, bitmap_cap) { set_error(e); return -1; } }
            (v.len(), nulls)
        }
        _ => { set_error("column is not i64, f64 or bool"); return -1; }
    };
    if !nulls_out.is_null() { *nulls_out = nulls; }
    n as i64
    })
}

/// Export a string (or string-dictionary) column in Arrow layout in one pass: `offsets_out` rows + 1 u32 entries,
/// `bytes_out` the concatenated UTF-8 (size it with kore_block_str_bytes), `bitmap_out` an optional validity bitmap
/// (see above), `nulls_out` the null count. Returns the row count, or -1 (also when the bytes exceed 4 GiB).
#[no_mangle]
pub unsafe extern "C" fn kore_block_export_str(
    ptr: *const KoreBlock, idx: usize,
    offsets_out: *mut u32, bytes_out: *mut u8, bytes_cap: u64,
    bitmap_out: *mut u8, bitmap_cap: u64, nulls_out: *mut u64,
) -> i64 {
    ffi_guard("kore_block_export_str", -1, || {
    let Some(col) = nth_column(ptr, idx) else { set_error("column index out of range"); return -1 };
    let Some(n) = str_rows(&col.data) else { set_error("column is not a string column"); return -1 };
    if offsets_out.is_null() { set_error("null offsets buffer"); return -1; }
    let offs = std::slice::from_raw_parts_mut(offsets_out, n + 1);
    let need_bits = (n + 7) / 8;
    let mut bits: Vec<u8> = Vec::new();
    let mut pos = 0usize;
    let mut nulls = 0u64;
    offs[0] = 0;
    let mut push = |i: usize, s: Option<&str>, offs: &mut [u32], bits: &mut Vec<u8>| -> bool {
        if let Some(s) = s {
            if pos + s.len() > bytes_cap as usize || pos + s.len() > u32::MAX as usize { return false; }
            if !bytes_out.is_null() { std::ptr::copy_nonoverlapping(s.as_ptr(), bytes_out.add(pos), s.len()); }
            pos += s.len();
            if !bits.is_empty() { set_bit(bits, i); }
        } else {
            if bits.is_empty() {
                // first null: every earlier row was valid
                *bits = vec![0u8; need_bits];
                for j in 0..i { set_bit(bits, j); }
            }
            nulls += 1;
        }
        offs[i + 1] = pos as u32;
        true
    };
    let ok = match &col.data {
        ColumnData::Str(v) => (0..n).all(|i| push(i, v[i].as_deref(), offs, &mut bits)),
        ColumnData::StrDict { codes, dict } => (0..n).all(|i| {
            let c = codes[i];
            push(i, if c == kore_core::DICT_NULL { None } else { dict.get(c as usize).map(|s| s.as_str()) }, offs, &mut bits)
        }),
        _ => false,
    };
    if !ok { set_error("string buffer too small or column exceeds 4 GiB"); return -1; }
    if nulls > 0 && !bitmap_out.is_null() {
        if (bitmap_cap as usize) < need_bits { set_error("validity buffer too small"); return -1; }
        std::ptr::copy_nonoverlapping(bits.as_ptr(), bitmap_out, need_bits);
    }
    if !nulls_out.is_null() { *nulls_out = nulls; }
    n as i64
    })
}

/// Add a fixed-width column from Arrow-layout buffers: `kind` 0 = i64, 1 = f64 (8-byte values), 2 = bool (bit-packed
/// values). `offset` is the array offset in rows (applies to values and bitmap); `bitmap` may be NULL (all valid).
#[no_mangle]
pub unsafe extern "C" fn kore_block_add_fixed_arrow(
    ptr: *mut KoreBlock, name: *const c_char, kind: u32,
    values: *const u8, bitmap: *const u8, offset: u64, len: u64,
) -> c_int {
    ffi_guard("kore_block_add_fixed_arrow", -1, || {
    if ptr.is_null() || (values.is_null() && len > 0) { set_error("kore_block_add_fixed_arrow: null argument"); return -1; }
    let Some(name) = col_name_arg(name) else { set_error("invalid column name"); return -1 };
    let (n, off) = (len as usize, offset as usize);
    let valid = |i: usize| bitmap.is_null() || get_bit(bitmap, off + i);
    let data = match kind {
        0 => {
            let v: &[i64] = if n == 0 { &[] } else { std::slice::from_raw_parts((values as *const i64).add(off), n) };
            ColumnData::Int64(v.iter().enumerate().map(|(i, &x)| if valid(i) { Some(x) } else { None }).collect())
        }
        1 => {
            let v: &[f64] = if n == 0 { &[] } else { std::slice::from_raw_parts((values as *const f64).add(off), n) };
            ColumnData::Float64(v.iter().enumerate().map(|(i, &x)| if valid(i) { Some(x) } else { None }).collect())
        }
        2 => ColumnData::Bool((0..n).map(|i| if valid(i) { Some(get_bit(values, off + i)) } else { None }).collect()),
        _ => { set_error("unknown fixed column kind"); return -1; }
    };
    push_column(ptr, name, data, n)
    })
}

/// Add a string column from Arrow-layout buffers: u32 `offsets` (rows + offset + 1 entries) into `bytes`,
/// optional validity bitmap, `offset` = array offset in rows. UTF-8 is validated; large columns are
/// materialised in parallel. Null rows ignore their bytes.
#[no_mangle]
pub unsafe extern "C" fn kore_block_add_str_arrow(
    ptr: *mut KoreBlock, name: *const c_char,
    offsets: *const u32, bytes: *const u8, bytes_len: u64,
    bitmap: *const u8, offset: u64, len: u64,
) -> c_int {
    ffi_guard("kore_block_add_str_arrow", -1, || {
    if ptr.is_null() || offsets.is_null() { set_error("kore_block_add_str_arrow: null argument"); return -1; }
    let Some(name) = col_name_arg(name) else { set_error("invalid column name"); return -1 };
    let (n, off) = (len as usize, offset as usize);
    let offs = std::slice::from_raw_parts(offsets.add(off), n + 1);
    let buf: &[u8] = if bytes.is_null() { &[] } else { std::slice::from_raw_parts(bytes, bytes_len as usize) };
    let bm: Option<&[u8]> = if bitmap.is_null() { None } else { Some(std::slice::from_raw_parts(bitmap, (off + n + 7) / 8)) };
    let one = |i: usize| -> Result<Option<String>, &'static str> {
        if let Some(bm) = bm { if bm[(off + i) >> 3] & (1 << ((off + i) & 7)) == 0 { return Ok(None); } }
        let (a, b) = (offs[i] as usize, offs[i + 1] as usize);
        match buf.get(a..b).filter(|_| a <= b).map(std::str::from_utf8) {
            Some(Ok(s)) => Ok(Some(s.to_string())),
            Some(Err(_)) => Err("string column contains invalid UTF-8"),
            None => Err("string offsets out of range"),
        }
    };
    let vals: Result<Vec<Option<String>>, &'static str> = if n >= 65_536 {
        use rayon::prelude::*;
        (0..n).into_par_iter().map(one).collect()
    } else {
        (0..n).map(one).collect()
    };
    match vals {
        Ok(v) => push_column(ptr, name, ColumnData::Str(v), n),
        Err(e) => { set_error(e); -1 }
    }
    })
}

/// Move every column of `src` to the end of `dst` (`src` is left empty and stays valid; free it as usual). Lets the
/// caller build the columns of one table in separate blocks on separate threads. A column whose row count differs from
/// the columns already in `dst` is refused (nothing is moved). Returns 0 or -1.
#[no_mangle]
pub unsafe extern "C" fn kore_block_append_columns(dst: *mut KoreBlock, src: *mut KoreBlock) -> c_int {
    ffi_guard("kore_block_append_columns", -1, || {
    if dst.is_null() || src.is_null() || dst == src { set_error("kore_block_append_columns: null or identical blocks"); return -1; }
    let (d, s) = (&mut (*dst).inner, &mut (*src).inner);
    let rows = if d.columns.is_empty() { s.num_rows } else { d.num_rows };
    if s.columns.iter().any(|c| c.data.len() != rows) { set_error("kore_block_append_columns: row counts differ"); return -1; }
    d.columns.append(&mut s.columns);
    d.num_rows = rows;
    s.num_rows = 0;
    0
    })
}

/// Add a string column given as ONE buffer of the `len` values joined by NUL bytes (the caller checked that no value
/// contains NUL, so the buffer holds exactly `len - 1` separators): no offsets array to build on the caller's side.
/// UTF-8 is validated; large columns are materialised in parallel. No nulls (use the offsets form for those).
#[no_mangle]
pub unsafe extern "C" fn kore_block_add_str_nul(
    ptr: *mut KoreBlock, name: *const c_char, bytes: *const u8, bytes_len: u64, len: u64,
) -> c_int {
    ffi_guard("kore_block_add_str_nul", -1, || {
    if ptr.is_null() || (bytes.is_null() && bytes_len > 0) { set_error("kore_block_add_str_nul: null argument"); return -1; }
    let Some(name) = col_name_arg(name) else { set_error("invalid column name"); return -1 };
    let n = len as usize;
    let buf: &[u8] = if bytes.is_null() { &[] } else { std::slice::from_raw_parts(bytes, bytes_len as usize) };
    if n == 0 { return push_column(ptr, name, ColumnData::Str(Vec::new()), 0); }
    let mut starts: Vec<usize> = Vec::with_capacity(n + 1);
    starts.push(0);
    for (i, &b) in buf.iter().enumerate() { if b == 0 { starts.push(i + 1); } }
    if starts.len() != n { set_error("string buffer does not hold exactly len - 1 separators"); return -1; }
    starts.push(buf.len() + 1); // the last value ends at buf.len(): end = next start - 1
    let one = |i: usize| -> Result<Option<String>, &'static str> {
        std::str::from_utf8(&buf[starts[i]..starts[i + 1] - 1]).map(|s| Some(s.to_string())).map_err(|_| "string column contains invalid UTF-8")
    };
    let vals: Result<Vec<Option<String>>, &'static str> = if n >= 65_536 {
        use rayon::prelude::*;
        (0..n).into_par_iter().map(one).collect()
    } else {
        (0..n).map(one).collect()
    };
    match vals {
        Ok(v) => push_column(ptr, name, ColumnData::Str(v), n),
        Err(e) => { set_error(e); -1 }
    }
    })
}

/// Add a dictionary-encoded string column: one `codes` byte per row (255 = null) indexing into a
/// dictionary of at most 254 strings given as `dict_len + 1` offsets into `dict_bytes` (UTF-8).
#[no_mangle]
pub unsafe extern "C" fn kore_block_add_strdict_v(
    ptr: *mut KoreBlock, name: *const c_char,
    codes: *const u8, len: u64,
    dict_offsets: *const u32, dict_bytes: *const u8, dict_bytes_len: u64, dict_len: u64,
) -> c_int {
    ffi_guard("kore_block_add_strdict_v", -1, || {
    if ptr.is_null() || codes.is_null() || dict_offsets.is_null() {
        set_error("kore_block_add_strdict_v: null argument");
        return -1;
    }
    let Some(name) = col_name_arg(name) else { set_error("invalid column name"); return -1 };
    if dict_len > 254 { set_error("dictionary has more than 254 entries"); return -1; }
    let offs = std::slice::from_raw_parts(dict_offsets, dict_len as usize + 1);
    let buf: &[u8] = if dict_bytes.is_null() { &[] } else { std::slice::from_raw_parts(dict_bytes, dict_bytes_len as usize) };
    let mut dict = Vec::with_capacity(dict_len as usize);
    for i in 0..dict_len as usize {
        let (a, b) = (offs[i] as usize, offs[i + 1] as usize);
        match buf.get(a..b).filter(|_| a <= b).map(std::str::from_utf8) {
            Some(Ok(s)) => dict.push(s.to_string()),
            Some(Err(_)) => { set_error("dictionary contains invalid UTF-8"); return -1; }
            None => { set_error("dictionary offsets out of range"); return -1; }
        }
    }
    let codes = std::slice::from_raw_parts(codes, len as usize).to_vec();
    if codes.iter().any(|&c| c != u8::MAX && c as usize >= dict.len()) {
        set_error("string code out of dictionary range");
        return -1;
    }
    let codes = codes.iter().map(|&c| if c == u8::MAX { kore_core::DICT_NULL } else { c as u32 }).collect();
    push_column(ptr, name, ColumnData::StrDict { codes, dict }, len as usize)
    })
}

/// For a dictionary-encoded string column returns 1 and writes the entry count and total dictionary
/// bytes; returns 0 for any other column and -1 if the index is out of range.
#[no_mangle]
pub unsafe extern "C" fn kore_block_strdict_info(
    ptr: *const KoreBlock, idx: usize, dict_len_out: *mut u64, dict_bytes_out: *mut u64,
) -> c_int {
    ffi_guard("kore_block_strdict_info", -1, || {
    let Some(col) = nth_column(ptr, idx) else { return -1 };
    match &col.data {
        ColumnData::StrDict { codes, dict } if codes_fit_u8(codes) => {
            if !dict_len_out.is_null() { *dict_len_out = dict.len() as u64; }
            if !dict_bytes_out.is_null() { *dict_bytes_out = dict.iter().map(|s| s.len() as u64).sum(); }
            1
        }
        _ => 0,
    }
    })
}

/// Export a dictionary-encoded string column: `codes_out` one byte per row (255 = null),
/// `dict_offsets_out` dict_len + 1 entries, `dict_bytes_out` the concatenated entries.
/// Size the buffers with kore_block_strdict_info. Returns row count or -1.
#[no_mangle]
pub unsafe extern "C" fn kore_block_get_strdict_v(
    ptr: *const KoreBlock, idx: usize,
    codes_out: *mut u8, dict_offsets_out: *mut u32, dict_bytes_out: *mut u8,
) -> i64 {
    ffi_guard("kore_block_get_strdict_v", -1, || {
    let Some(col) = nth_column(ptr, idx) else { set_error("column index out of range"); return -1 };
    let ColumnData::StrDict { codes, dict } = &col.data else { set_error("column is not dictionary-encoded"); return -1 };
    if !codes_fit_u8(codes) { set_error("column is not dictionary-encoded"); return -1; }
    if codes_out.is_null() || dict_offsets_out.is_null() { set_error("null output buffer"); return -1; }
    for (i, &c) in codes.iter().enumerate() { *codes_out.add(i) = if c == kore_core::DICT_NULL { u8::MAX } else { c as u8 }; }
    let mut pos = 0usize;
    *dict_offsets_out = 0;
    for (i, s) in dict.iter().enumerate() {
        if !dict_bytes_out.is_null() { std::ptr::copy_nonoverlapping(s.as_ptr(), dict_bytes_out.add(pos), s.len()); }
        pos += s.len();
        *dict_offsets_out.add(i + 1) = pos as u32;
    }
    codes.len() as i64
    })
}

/// True when a dictionary column's codes fit the one-byte C layout (255 = null). Columns read from a
/// .kore file always do; a dictionary with a code of 255 or more (more than 255 values, possible in
/// memory since kore-core's u32 codes) is presented to C as a plain string column instead.
fn codes_fit_u8(codes: &[u32]) -> bool {
    codes.iter().all(|&c| c == kore_core::DICT_NULL || c < u8::MAX as u32)
}

/// Column type by index: 0=int64, 1=float64, 2=bool, 3=string, 4=string-dict; -1 if out of range.
#[no_mangle]
pub unsafe extern "C" fn kore_block_col_type(block: *const KoreBlock, idx: usize) -> c_int {
    ffi_guard("kore_block_col_type", -1, || {
    let block = match block.as_ref() { Some(b) => b, None => return -1 };
    match block.inner.columns.get(idx).map(|c| &c.data) {
        Some(ColumnData::Int64(_))   => 0,
        Some(ColumnData::Float64(_)) => 1,
        Some(ColumnData::Bool(_))    => 2,
        Some(ColumnData::Str(_))     => 3,
        Some(ColumnData::StrDict { codes, .. }) if codes_fit_u8(codes) => 4,
        Some(ColumnData::StrDict { .. }) => 3,
        None => -1,
    }
    })
}

/// Get Int64 column data by name.
/// Returns number of values written, or -1 on error.
#[no_mangle]
pub unsafe extern "C" fn kore_block_get_i64(
    ptr:    *const KoreBlock,
    col:    *const c_char,
    out:    *mut c_longlong,
    maxlen: u64,
) -> i64 {
    ffi_guard("kore_block_get_i64", -1, || {
    if ptr.is_null() || col.is_null() || out.is_null() { return -1; }
    let col_name = match CStr::from_ptr(col).to_str() { Ok(s) => s, Err(_) => return -1 };
    let block = &(*ptr).inner;
    let column = match block.columns.iter().find(|c| c.name == col_name) {
        Some(c) => c, None => { set_error(format!("column not found: {col_name}")); return -1; }
    };
    match &column.data {
        ColumnData::Int64(v) => {
            let n = v.len().min(maxlen as usize);
            let out_slice = std::slice::from_raw_parts_mut(out, n);
            for (i, val) in v[..n].iter().enumerate() {
                out_slice[i] = val.unwrap_or(0);
            }
            n as i64
        }
        ColumnData::Float64(v) => {
            // Allow reading float column as i64 (truncated)
            let n = v.len().min(maxlen as usize);
            let out_slice = std::slice::from_raw_parts_mut(out, n);
            for (i, val) in v[..n].iter().enumerate() {
                out_slice[i] = val.unwrap_or(0.0) as c_longlong;
            }
            n as i64
        }
        _ => { set_error("column is not numeric"); -1 }
    }
    })
}

// ── Internal helpers ──────────────────────────────────────────────────────────

unsafe fn ptr_to_str<'a>(p: *const c_char) -> Option<&'a str> {
    if p.is_null() { return None; }
    CStr::from_ptr(p).to_str().ok()
}

fn load_csv_into(ctx: &mut KqlContext, table_name: &str, path: &str) -> Result<(), String> {
    use std::io::{BufRead, BufReader};
    use std::collections::HashMap;

    // ── Pass 1: read header + 2 000 sample rows → determine column types ──────
    let file1 = std::fs::File::open(path).map_err(|e| format!("open {path}: {e}"))?;
    let mut r1 = BufReader::new(file1);

    let mut hdr = String::new();
    r1.read_line(&mut hdr).map_err(|e| e.to_string())?;
    let headers: Vec<String> = hdr.trim_end().split(',')
        .map(|h| h.trim().trim_matches('"').to_string()).collect();
    let nc = headers.len();

    const SAMPLE: usize = 2_000;
    // For each column: track if all non-empty values parse as i64, f64, and cardinality.
    let mut all_i64:   Vec<bool> = vec![true; nc];
    let mut all_f64:   Vec<bool> = vec![true; nc];
    let mut seen:      Vec<HashMap<[u8; 16], ()>> = (0..nc).map(|_| HashMap::new()).collect();
    let mut seen_many: Vec<bool> = vec![false; nc];  // >255 unique
    let mut any_val:   Vec<bool> = vec![false; nc];
    let mut nsampled = 0usize;

    let mut line = String::new();
    while nsampled < SAMPLE {
        line.clear();
        if r1.read_line(&mut line).map_err(|e| e.to_string())? == 0 { break; }
        let trimmed = line.trim_end();
        if trimmed.is_empty() { continue; }
        let vals: Vec<&str> = trimmed.splitn(nc, ',').collect();
        for i in 0..nc {
            let v = vals.get(i).map(|s| s.trim().trim_matches('"')).unwrap_or("");
            if v.is_empty() { continue; }
            any_val[i] = true;
            if all_i64[i] && v.parse::<i64>().is_err() { all_i64[i] = false; }
            if all_f64[i] && v.parse::<f64>().is_err() { all_f64[i] = false; }
            if !seen_many[i] {
                // cheap 16-byte key from first 16 bytes of value
                let mut key = [0u8; 16];
                let b = v.as_bytes();
                let n = b.len().min(16);
                key[..n].copy_from_slice(&b[..n]);
                key[15] = b.len() as u8;
                seen[i].insert(key, ());
                if seen[i].len() > 255 { seen_many[i] = true; }
            }
        }
        nsampled += 1;
    }

    #[derive(Clone, PartialEq)]
    enum CT { Int64, Float64, StrDict, Str }
    let col_types: Vec<CT> = (0..nc).map(|i| {
        if !any_val[i]       { return CT::Str; }
        if all_i64[i]        { return CT::Int64; }
        if all_f64[i]        { return CT::Float64; }
        if !seen_many[i]     { return CT::StrDict; }
        CT::Str
    }).collect();

    // ── Pass 2: read full file directly into typed columns ───────────────────
    // No intermediate String storage for numeric columns — direct parse.
    let file2 = std::fs::File::open(path).map_err(|e| format!("open {path}: {e}"))?;
    let mut r2 = BufReader::new(file2);
    let mut skip = String::new();
    r2.read_line(&mut skip).map_err(|e| e.to_string())?;   // skip header

    let cap = 1_100_000usize;
    let mut i64_cols:  Vec<Vec<Option<i64>>>    = (0..nc).map(|i| if col_types[i]==CT::Int64   { Vec::with_capacity(cap) } else { vec![] }).collect();
    let mut f64_cols:  Vec<Vec<Option<f64>>>    = (0..nc).map(|i| if col_types[i]==CT::Float64 { Vec::with_capacity(cap) } else { vec![] }).collect();
    let mut str_cols:  Vec<Vec<Option<String>>> = (0..nc).map(|i| if col_types[i]==CT::Str     { Vec::with_capacity(cap) } else { vec![] }).collect();
    // StrDict state per column
    let mut sd_codes:  Vec<Vec<u8>>             = (0..nc).map(|i| if col_types[i]==CT::StrDict { Vec::with_capacity(cap) } else { vec![] }).collect();
    let mut sd_dict:   Vec<Vec<String>>         = vec![vec![]; nc];
    let mut sd_map:    Vec<HashMap<String, u8>> = vec![HashMap::new(); nc];

    let mut line2 = String::new();
    let mut nr = 0usize;
    loop {
        line2.clear();
        if r2.read_line(&mut line2).map_err(|e| e.to_string())? == 0 { break; }
        let trimmed = line2.trim_end();
        if trimmed.is_empty() { continue; }
        nr += 1;
        let vals: Vec<&str> = trimmed.splitn(nc, ',').collect();
        for i in 0..nc {
            let v = vals.get(i).map(|s| s.trim().trim_matches('"')).unwrap_or("");
            match col_types[i] {
                CT::Int64   => i64_cols[i].push(if v.is_empty() { None } else { v.parse().ok() }),
                CT::Float64 => f64_cols[i].push(if v.is_empty() { None } else { v.parse().ok() }),
                CT::Str     => str_cols[i].push(if v.is_empty() { None } else { Some(v.to_string()) }),
                CT::StrDict => {
                    if v.is_empty() {
                        sd_codes[i].push(u8::MAX);
                    } else if let Some(&code) = sd_map[i].get(v) {
                        sd_codes[i].push(code);
                    } else if sd_dict[i].len() < 255 {
                        let code = sd_dict[i].len() as u8;
                        sd_map[i].insert(v.to_string(), code);
                        sd_dict[i].push(v.to_string());
                        sd_codes[i].push(code);
                    } else {
                        // cardinality overflowed sample estimate — treat as plain Str
                        sd_codes[i].push(0);
                    }
                }
            }
        }
    }

    // ── Build DataBlock ───────────────────────────────────────────────────────
    let mut columns = vec![];
    for (i, name) in headers.iter().enumerate() {
        let data = match col_types[i] {
            CT::Int64   => ColumnData::Int64(std::mem::take(&mut i64_cols[i])),
            CT::Float64 => ColumnData::Float64(std::mem::take(&mut f64_cols[i])),
            CT::Str     => ColumnData::Str(std::mem::take(&mut str_cols[i])),
            CT::StrDict => ColumnData::StrDict {
                codes: std::mem::take(&mut sd_codes[i]).into_iter().map(|c| if c == u8::MAX { kore_core::DICT_NULL } else { c as u32 }).collect(),
                dict:  std::mem::take(&mut sd_dict[i]),
            },
        };
        columns.push(Column { name: name.clone(), data });
    }
    ctx.register(table_name, DataBlock { columns, num_rows: nr });
    Ok(())
}

fn block_to_json_stripped(block: &DataBlock) -> String {
    let mut rows = vec![];
    for r in 0..block.num_rows {
        let mut obj = serde_json::Map::new();
        for col in &block.columns {
            let key = col.name.rfind('.').map(|i| &col.name[i+1..]).unwrap_or(&col.name).to_string();
            let val = col.data.get_value(r);
            let jv = match val {
                kore_core::Value::Int(i)   => serde_json::json!(i),
                kore_core::Value::Float(f) => serde_json::json!(f),
                kore_core::Value::Bool(b)  => serde_json::json!(b),
                kore_core::Value::Str(s)   => serde_json::json!(s),
                kore_core::Value::Array(_) => serde_json::json!([]),
                kore_core::Value::Map(_)   => serde_json::json!({}),
                kore_core::Value::Null     => serde_json::Value::Null,
            };
            obj.insert(key, jv);
        }
        rows.push(serde_json::Value::Object(obj));
    }
    serde_json::to_string(&rows).unwrap_or_else(|_| "[]".into())
}


// ── Native aggregates (MCP query hot path) ──────────────────────────────────
// Distinct/min/max over a raw numeric buffer, for callers (the Python MCP
// server) that would otherwise sort in numpy. Distinct is exact: f64
// values are normalized to bits with -0.0 == 0.0 and every NaN counting
// once, matching Python set semantics. Min/max follow Python's
// order-dependent NaN semantics (a leading NaN stays the min/max).
// The sum is deliberately NOT here: float sums need compensated /
// long-double accumulation, which the caller already does exactly.

fn distinct_u64<T: Copy>(vals: &[T], norm: impl Fn(T) -> u64) -> u64 {
    // Open-addressing hash set over the normalized bit patterns: no
    // sorted copy of the column (that lost to numpy's unique). Load
    // factor <= 1/2. Hash is one multiply + xor-shift (fx-style).
    // The shift is 32, not 29: with 29, integer-valued floats (amounts,
    // counts — 50k distinct values in 1M rows) clustered badly and took
    // ~41 ms; shift 32 measured ~10 ms there and ~9-11 ms on sequential
    // values (was ~22 ms), at a small cost on random bits (~16 vs
    // ~14.5 ms). Worst case matters more than the random best case.
    // Parallel hash partitioning and radix sort were measured and
    // rejected: under a ~1.5-CPU quota both were slower.
    let cap = (vals.len() * 2).next_power_of_two().max(16);
    let mask = cap - 1;
    let mut table = vec![0u64; cap];
    let mut occupied = vec![false; cap];
    let mut count = 0u64;
    for &v in vals {
        let b = norm(v);
        let h = (b ^ 0x9E37_79B9_7F4A_7C15).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let mut i = ((h ^ (h >> 32)) as usize) & mask;
        loop {
            if !occupied[i] {
                occupied[i] = true;
                table[i] = b;
                count += 1;
                break;
            }
            if table[i] == b { break; }
            i = (i + 1) & mask;
        }
    }
    count
}

/// Distinct count and min/max of `len` f64 values. Returns 0, or -1 on
/// null pointers (len 0 writes distinct 0 and min/max 0.0).
#[no_mangle]
pub unsafe extern "C" fn kore_aggregate_f64(data: *const c_double, len: u64, distinct_out: *mut u64, min_out: *mut c_double, max_out: *mut c_double) -> c_int {
    ffi_guard("kore_aggregate_f64", -1, || {
    if distinct_out.is_null() || min_out.is_null() || max_out.is_null() || (len > 0 && data.is_null()) {
        set_error("kore_aggregate_f64: null pointer");
        return -1;
    }
    if len == 0 {
        *distinct_out = 0; *min_out = 0.0; *max_out = 0.0;
        return 0;
    }
    let vals = std::slice::from_raw_parts(data, len as usize);
    let (mut lo, mut hi) = (vals[0], vals[0]);
    for &v in &vals[1..] {
        if v < lo { lo = v; }
        if v > hi { hi = v; }
    }
    *distinct_out = distinct_u64(vals, |v| {
        if v == 0.0 { 0 } else if v.is_nan() { f64::NAN.to_bits() } else { v.to_bits() }
    });
    *min_out = lo; *max_out = hi;
    0
    })
}

/// Distinct count and min/max of `len` i64 values. Returns 0, or -1 on
/// null pointers (len 0 writes distinct 0 and min/max 0).
#[no_mangle]
pub unsafe extern "C" fn kore_aggregate_i64(data: *const c_longlong, len: u64, distinct_out: *mut u64, min_out: *mut c_longlong, max_out: *mut c_longlong) -> c_int {
    ffi_guard("kore_aggregate_i64", -1, || {
    if distinct_out.is_null() || min_out.is_null() || max_out.is_null() || (len > 0 && data.is_null()) {
        set_error("kore_aggregate_i64: null pointer");
        return -1;
    }
    if len == 0 {
        *distinct_out = 0; *min_out = 0; *max_out = 0;
        return 0;
    }
    let vals = std::slice::from_raw_parts(data, len as usize);
    let (mut lo, mut hi) = (vals[0], vals[0]);
    for &v in &vals[1..] {
        if v < lo { lo = v; }
        if v > hi { hi = v; }
    }
    *distinct_out = distinct_u64(vals, |v| v as u64);
    *min_out = lo; *max_out = hi;
    0
    })
}

#[cfg(test)]
mod native_column_tests {
    use super::*;

    fn cname(s: &str) -> CString { CString::new(s).unwrap() }

    unsafe fn add_strs(b: *mut KoreBlock, name: &str, vals: &[Option<&str>]) {
        let mut offs = vec![0u32];
        let mut bytes = Vec::new();
        let mut valid = Vec::new();
        for v in vals {
            if let Some(s) = v { bytes.extend_from_slice(s.as_bytes()); }
            valid.push(v.is_some() as u8);
            offs.push(bytes.len() as u32);
        }
        let n = cname(name);
        assert_eq!(kore_block_add_str_v(b, n.as_ptr(), offs.as_ptr(), bytes.as_ptr(), bytes.len() as u64,
                                        valid.as_ptr(), vals.len() as u64), 0);
    }

    unsafe fn read_strs(b: *const KoreBlock, idx: usize) -> Vec<Option<String>> {
        let total = kore_block_str_bytes(b, idx);
        assert!(total >= 0);
        let n = kore_block_num_rows(b) as usize;
        let mut offs = vec![0u32; n + 1];
        let mut bytes = vec![0u8; total as usize + 1];
        let mut valid = vec![0u8; n];
        assert_eq!(kore_block_get_str_v(b, idx, offs.as_mut_ptr(), bytes.as_mut_ptr(), bytes.len() as u64,
                                        valid.as_mut_ptr()), n as i64);
        (0..n).map(|i| if valid[i] == 0 { None } else {
            Some(String::from_utf8(bytes[offs[i] as usize..offs[i + 1] as usize].to_vec()).unwrap())
        }).collect()
    }

    /// Arrow-layout exports and imports: values, validity bitmaps (with an array offset), strings, NUL-joined strings,
    /// column append, and the refusals (bad UTF-8, wrong separator count, small buffers, row mismatch).
    #[test]
    fn arrow_layout_roundtrip_and_refusals() {
        unsafe {
            let n = 70_000usize;
            let ints: Vec<i64> = (0..n as i64).map(|i| if i % 3 == 0 { i64::MIN + i } else { i * 1_000_003 }).collect();
            let valid_bits = |f: &dyn Fn(usize) -> bool| { let mut b = vec![0u8; (n + 7) / 8]; for i in 0..n { if f(i) { b[i >> 3] |= 1 << (i & 7); } } b };
            let bm = valid_bits(&|i| i % 5 != 0);
            let b = kore_block_new();
            let nm = cname("i");
            assert_eq!(kore_block_add_fixed_arrow(b, nm.as_ptr(), 0, ints.as_ptr() as *const u8, bm.as_ptr(), 0, n as u64), 0);
            let fl: Vec<f64> = (0..n).map(|i| i as f64 / 3.0).collect();
            assert_eq!(kore_block_add_fixed_arrow(b, cname("f").as_ptr(), 1, fl.as_ptr() as *const u8, std::ptr::null(), 0, n as u64), 0);
            let bools = valid_bits(&|i| i % 2 == 0);
            assert_eq!(kore_block_add_fixed_arrow(b, cname("b").as_ptr(), 2, bools.as_ptr(), bm.as_ptr(), 0, n as u64), 0);
            // strings joined by NUL, with empty values and non-ASCII
            let vals: Vec<String> = (0..n).map(|i| match i % 4 { 0 => String::new(), 1 => format!("s{i}"), 2 => "\u{e9}\u{4e2d}".into(), _ => "x".into() }).collect();
            let joined = vals.join("\0");
            assert_eq!(kore_block_add_str_nul(b, cname("s").as_ptr(), joined.as_ptr(), joined.len() as u64, n as u64), 0);
            assert_eq!(kore_block_num_rows(b), n as u64);

            let mut vbuf = vec![0u8; n * 8];
            let mut bbuf = vec![0u8; (n + 7) / 8];
            let mut nulls = 0u64;
            assert_eq!(kore_block_export_fixed(b, 0, vbuf.as_mut_ptr(), vbuf.len() as u64, bbuf.as_mut_ptr(), bbuf.len() as u64, &mut nulls), n as i64);
            assert_eq!(nulls, (0..n).filter(|i| i % 5 == 0).count() as u64);
            assert_eq!(bbuf, bm);
            let got = std::slice::from_raw_parts(vbuf.as_ptr() as *const i64, n);
            assert!((0..n).all(|i| if i % 5 == 0 { got[i] == 0 } else { got[i] == ints[i] }));
            // too-small buffers are refused, not overrun
            assert_eq!(kore_block_export_fixed(b, 0, vbuf.as_mut_ptr(), 8, bbuf.as_mut_ptr(), bbuf.len() as u64, &mut nulls), -1);
            // no nulls: the bitmap is not touched
            let mut fbuf = vec![0u8; n * 8];
            let mut bb = vec![0xAAu8; (n + 7) / 8];
            assert_eq!(kore_block_export_fixed(b, 1, fbuf.as_mut_ptr(), fbuf.len() as u64, bb.as_mut_ptr(), bb.len() as u64, &mut nulls), n as i64);
            assert_eq!(nulls, 0);
            assert!(bb.iter().all(|&x| x == 0xAA));
            // bool values are bit-packed
            let mut bvals = vec![0u8; (n + 7) / 8];
            assert_eq!(kore_block_export_fixed(b, 2, bvals.as_mut_ptr(), bvals.len() as u64, std::ptr::null_mut(), 0, &mut nulls), n as i64);
            assert_eq!(nulls, (0..n).filter(|i| i % 5 == 0).count() as u64);
            assert!((0..n).all(|i| i % 5 == 0 || ((bvals[i >> 3] >> (i & 7)) & 1 == 1) == (i % 2 == 0)));

            let total = kore_block_str_bytes(b, 3) as usize;
            let mut offs = vec![0u32; n + 1];
            let mut data = vec![0u8; total];
            assert_eq!(kore_block_export_str(b, 3, offs.as_mut_ptr(), data.as_mut_ptr(), total as u64, std::ptr::null_mut(), 0, &mut nulls), n as i64);
            assert_eq!(nulls, 0);
            assert!((0..n).all(|i| &data[offs[i] as usize..offs[i + 1] as usize] == vals[i].as_bytes()));
            assert_eq!(kore_block_export_str(b, 3, offs.as_mut_ptr(), data.as_mut_ptr(), (total - 1) as u64, std::ptr::null_mut(), 0, &mut nulls), -1);
            assert_eq!(kore_block_export_str(b, 0, offs.as_mut_ptr(), data.as_mut_ptr(), total as u64, std::ptr::null_mut(), 0, &mut nulls), -1);

            // strings with nulls through the offsets form, with an array offset of 3 rows
            let (so, sd) = (&offs[..], &data[..]);
            let sbm = valid_bits(&|i| i % 7 != 0);
            let c = kore_block_new();
            let m = 1000usize;
            assert_eq!(kore_block_add_str_arrow(c, cname("t").as_ptr(), so.as_ptr(), sd.as_ptr(), sd.len() as u64, sbm.as_ptr(), 3, m as u64), 0);
            let mut o2 = vec![0u32; m + 1];
            let mut d2 = vec![0u8; total];
            let mut b2 = vec![0u8; (m + 7) / 8];
            assert_eq!(kore_block_export_str(c, 0, o2.as_mut_ptr(), d2.as_mut_ptr(), total as u64, b2.as_mut_ptr(), b2.len() as u64, &mut nulls), m as i64);
            assert_eq!(nulls, (0..m).filter(|i| (i + 3) % 7 == 0).count() as u64);
            for i in 0..m {
                let valid = (b2[i >> 3] >> (i & 7)) & 1 == 1;
                assert_eq!(valid, (i + 3) % 7 != 0);
                if valid { assert_eq!(&d2[o2[i] as usize..o2[i + 1] as usize], vals[i + 3].as_bytes()); }
            }
            kore_block_free(c);

            // refusals
            let d = kore_block_new();
            let bad = [0xffu8, 0xfe];
            assert_eq!(kore_block_add_str_nul(d, cname("x").as_ptr(), bad.as_ptr(), 2, 1), -1);
            assert_eq!(kore_block_add_str_nul(d, cname("x").as_ptr(), b"a\0b\0c".as_ptr(), 5, 2), -1); // 2 separators for 2 values
            let offs_bad = [0u32, 9];
            assert_eq!(kore_block_add_str_arrow(d, cname("x").as_ptr(), offs_bad.as_ptr(), b"ab".as_ptr(), 2, std::ptr::null(), 0, 1), -1);
            assert_eq!(kore_block_num_cols(d), 0);

            // append moves columns, keeps the row count, refuses a mismatch
            let e = kore_block_new();
            assert_eq!(kore_block_append_columns(e, b), 0);
            assert_eq!(kore_block_num_cols(e), 4);
            assert_eq!(kore_block_num_cols(b), 0);
            assert_eq!(kore_block_num_rows(e), n as u64);
            let short = kore_block_new();
            assert_eq!(kore_block_add_str_nul(short, cname("z").as_ptr(), b"a\0b".as_ptr(), 3, 2), 0);
            assert_eq!(kore_block_append_columns(e, short), -1);
            assert_eq!(kore_block_num_cols(e), 4);
            // the merged block writes and reads back
            let mut len = 0usize;
            let ptr = kore_write_table(e, 0, &mut len);
            assert!(!ptr.is_null());
            let h = kore_read_table(ptr, len, std::ptr::null(), 0);
            assert!(!h.is_null());
            assert_eq!(kore_block_num_rows(h), n as u64);
            kore_free_bytes(ptr, len);
            for p in [h, e, d, short, b] { kore_block_free(p); }
        }
    }

    #[test]
    fn table_exports_roundtrip_with_projection_and_dictionary_codes() {
        unsafe {
            let n = 70_000usize; // above the parallel-expansion threshold
            let words = ["alpha", "b\u{e9}ta \u{1F33C}", "", "gamma"];
            let codes: Vec<u32> = (0..n).map(|i| if i % 17 == 0 { 0 } else { 1 + (i % 4) as u32 }).collect();
            let dict_bytes: Vec<u8> = words.iter().flat_map(|w| w.bytes()).collect();
            let mut doffs = vec![0u32];
            for w in &words { doffs.push(doffs.last().unwrap() + w.len() as u32); }
            let ints: Vec<i64> = (0..n as i64).map(|i| if i == 3 { i64::MAX } else { i - 1000 }).collect();
            let b = kore_block_new();
            assert_eq!(kore_block_add_i64_v(b, cname("n").as_ptr(), ints.as_ptr(), std::ptr::null(), n as u64), 0);
            assert_eq!(kore_block_add_strdict32_v(b, cname("s").as_ptr(), codes.as_ptr(), n as u64, doffs.as_ptr(),
                                                  dict_bytes.as_ptr(), dict_bytes.len() as u64, 4), 0);
            let bad = vec![5u32; 3];
            assert_eq!(kore_block_add_strdict32_v(b, cname("x").as_ptr(), bad.as_ptr(), 3, doffs.as_ptr(),
                                                  dict_bytes.as_ptr(), dict_bytes.len() as u64, 4), -1);
            for compat in [0u32, 1] {
                let mut len = 0usize;
                let p = kore_write_table(b, compat, &mut len);
                assert!(!p.is_null());
                let bytes = std::slice::from_raw_parts(p, len).to_vec();
                kore_free_bytes(p, len);
                assert_eq!(&bytes[..5], b"KORE2");
                // all columns
                let r = kore_read_table(bytes.as_ptr(), bytes.len(), std::ptr::null(), 0);
                assert!(!r.is_null());
                assert_eq!(kore_block_num_rows(r), n as u64);
                let back = read_strs(r, 1);
                assert_eq!(back[0], None);
                assert_eq!(back[1].as_deref(), Some("b\u{e9}ta \u{1F33C}"));
                assert_eq!(back[2].as_deref(), Some(""));
                assert_eq!(back[4].as_deref(), Some("alpha"));
                // dictionary view of the string column: 32-bit codes, 0 = null
                assert_eq!(kore_block_strdict32_info(r, 1, std::ptr::null_mut(), std::ptr::null_mut()), 0);
                assert_eq!(kore_block_dictify(r, 1, 10), 4);
                assert_eq!(kore_block_dictify(r, 0, 10), 0); // not a string column
                assert_eq!(kore_block_dictify(r, 9, 10), -1);
                let (mut dl, mut db) = (0u64, 0u64);
                assert_eq!(kore_block_strdict32_info(r, 1, &mut dl, &mut db), 1);
                assert_eq!(dl, 4);
                assert_eq!(db as usize, dict_bytes.len());
                let mut c2 = vec![0u32; n];
                let mut o2 = vec![0u32; 5];
                let mut b2 = vec![0u8; db as usize];
                assert_eq!(kore_block_get_strdict32_v(r, 1, c2.as_mut_ptr(), o2.as_mut_ptr(), b2.as_mut_ptr()), n as i64);
                // dictionary order is first-seen, so compare decoded rows
                for i in 0..n {
                    let got = if c2[i] == 0 { None } else {
                        let k = c2[i] as usize - 1;
                        Some(String::from_utf8(b2[o2[k] as usize..o2[k + 1] as usize].to_vec()).unwrap())
                    };
                    let want = if codes[i] == 0 { None } else { Some(words[codes[i] as usize - 1].to_string()) };
                    assert_eq!(got, want, "row {i}");
                }
                let mut out = vec![0i64; n];
                assert_eq!(kore_block_get_i64_v(r, 0, out.as_mut_ptr(), std::ptr::null_mut(), n as u64), n as i64);
                assert_eq!(out, ints);
                kore_block_free(r);
                // projection: one column, then an unknown name
                let names = [cname("s")];
                let ptrs = [names[0].as_ptr()];
                let r = kore_read_table(bytes.as_ptr(), bytes.len(), ptrs.as_ptr(), 1);
                assert!(!r.is_null());
                assert_eq!(kore_block_num_cols(r), 1);
                kore_block_free(r);
                let nope = [cname("nope")];
                let pn = [nope[0].as_ptr()];
                assert!(kore_read_table(bytes.as_ptr(), bytes.len(), pn.as_ptr(), 1).is_null());
                assert!(kore_read_table(bytes.as_ptr(), 20, std::ptr::null(), 0).is_null()); // truncated
            }
            kore_block_free(b);
        }
    }

    #[test]
    fn nullable_columns_roundtrip_through_the_file_format() {
        unsafe {
            let n = 3000usize;
            let ints: Vec<i64> = (0..n as i64).map(|i| if i == 5 { i64::MIN } else { i * 3 }).collect();
            let int_valid: Vec<u8> = (0..n).map(|i| (i % 11 != 0) as u8).collect();
            let floats: Vec<f64> = (0..n).map(|i| if i % 13 == 1 { f64::NAN } else { i as f64 * 0.5 }).collect();
            let float_valid: Vec<u8> = (0..n).map(|i| (i % 9 != 0) as u8).collect();
            let bools: Vec<u8> = (0..n).map(|i| (i % 2) as u8).collect();
            let bool_valid: Vec<u8> = (0..n).map(|i| (i % 7 != 0) as u8).collect();
            let unique: Vec<String> = (0..n).map(|i| format!("user-{i}-\u{e9}\u{1f600}")).collect();
            let uniq_refs: Vec<Option<&str>> = unique.iter().enumerate()
                .map(|(i, s)| if i % 5 == 0 { None } else { Some(s.as_str()) }).collect();
            let low_refs: Vec<Option<&str>> = (0..n).map(|i| match i % 5 { 0 => None, 1 => Some("US"), 2 => Some(""), _ => Some("EU") }).collect();

            let b = kore_block_new();
            assert_eq!(kore_block_add_i64_v(b, cname("i").as_ptr(), ints.as_ptr(), int_valid.as_ptr(), n as u64), 0);
            assert_eq!(kore_block_add_f64_v(b, cname("f").as_ptr(), floats.as_ptr(), float_valid.as_ptr(), n as u64), 0);
            assert_eq!(kore_block_add_bool_v(b, cname("b").as_ptr(), bools.as_ptr(), bool_valid.as_ptr(), n as u64), 0);
            add_strs(b, "uniq", &uniq_refs);
            add_strs(b, "low", &low_refs);

            let mut len = 0usize;
            let bytes = kore_write_bytes(b, &mut len);
            assert!(!bytes.is_null());
            let r = kore_read_bytes(bytes, len);
            assert!(!r.is_null());
            kore_free_bytes(bytes, len);
            kore_block_free(b);

            let mut iv = vec![0i64; n]; let mut ivalid = vec![0u8; n];
            assert_eq!(kore_block_get_i64_v(r, 0, iv.as_mut_ptr(), ivalid.as_mut_ptr(), n as u64), n as i64);
            assert_eq!(ivalid, int_valid);
            for i in 0..n { if int_valid[i] == 1 { assert_eq!(iv[i], ints[i]); } }
            assert_eq!(iv[5], i64::MIN, "i64::MIN must be an ordinary value");

            let mut fv = vec![0f64; n]; let mut fvalid = vec![0u8; n];
            assert_eq!(kore_block_get_f64_v(r, 1, fv.as_mut_ptr(), fvalid.as_mut_ptr(), n as u64), n as i64);
            assert_eq!(fvalid, float_valid);
            for i in 0..n {
                if float_valid[i] == 1 {
                    if floats[i].is_nan() { assert!(fv[i].is_nan() && fvalid[i] == 1, "row {i}: NaN lost"); }
                    else { assert_eq!(fv[i], floats[i]); }
                }
            }

            let mut bv = vec![0u8; n]; let mut bvalid = vec![0u8; n];
            assert_eq!(kore_block_get_bool_v(r, 2, bv.as_mut_ptr(), bvalid.as_mut_ptr(), n as u64), n as i64);
            assert_eq!(bvalid, bool_valid);
            for i in 0..n { if bool_valid[i] == 1 { assert_eq!(bv[i], bools[i]); } }

            let got_u = read_strs(r, 3);
            let got_l = read_strs(r, 4);
            for i in 0..n {
                assert_eq!(got_u[i].as_deref(), uniq_refs[i], "unique row {i}");
                assert_eq!(got_l[i].as_deref(), low_refs[i], "low-cardinality row {i}");
            }
            kore_block_free(r);
        }
    }

    #[test]
    fn wide_in_memory_dictionary_is_a_string_column_to_c() {
        // kore-core codes are u32: a dictionary with a code of 255 or more cannot use the one-byte C
        // layout, so C sees a plain string column (type 3) and the dictionary getters refuse it.
        unsafe {
            let n = 600usize;
            let dict: Vec<String> = (0..300).map(|i| format!("v{i}")).collect();
            let codes: Vec<u32> = (0..n).map(|i| if i % 7 == 0 { kore_core::DICT_NULL } else { (i % 300) as u32 }).collect();
            let b = kore_block_new();
            assert_eq!(push_column(b, "w".into(), ColumnData::StrDict { codes, dict: dict.clone() }, n), 0);
            assert_eq!(kore_block_col_type(b, 0), 3);
            let (mut dl, mut db) = (0u64, 0u64);
            assert_eq!(kore_block_strdict_info(b, 0, &mut dl, &mut db), 0);
            let mut c = vec![0u8; n];
            let mut o = vec![0u32; 301];
            let mut d = vec![0u8; 4096];
            assert_eq!(kore_block_get_strdict_v(b, 0, c.as_mut_ptr(), o.as_mut_ptr(), d.as_mut_ptr()), -1);
            let rows = read_strs(b, 0);
            for i in 0..n {
                let want = if i % 7 == 0 { None } else { Some(dict[i % 300].clone()) };
                assert_eq!(rows[i], want, "row {i}");
            }
            kore_block_free(b);
        }
    }

    #[test]
    fn dictionary_strings_roundtrip_through_the_file_format() {
        unsafe {
            let n = 5000usize;
            let dict = ["US", "EU", "", "caf\u{e9}\u{1f600}"];
            let mut offs = vec![0u32];
            let mut bytes = Vec::new();
            for s in dict { bytes.extend_from_slice(s.as_bytes()); offs.push(bytes.len() as u32); }
            let codes: Vec<u8> = (0..n).map(|i| if i % 6 == 0 { 255 } else { (i % 4) as u8 }).collect();

            let b = kore_block_new();
            assert_eq!(kore_block_add_strdict_v(b, cname("r").as_ptr(), codes.as_ptr(), n as u64,
                offs.as_ptr(), bytes.as_ptr(), bytes.len() as u64, dict.len() as u64), 0);
            // out-of-range code is rejected
            let bad = [9u8];
            assert_eq!(kore_block_add_strdict_v(b, cname("x").as_ptr(), bad.as_ptr(), 1,
                offs.as_ptr(), bytes.as_ptr(), bytes.len() as u64, dict.len() as u64), -1);

            let mut len = 0usize;
            let out = kore_write_bytes(b, &mut len);
            let r = kore_read_bytes(out, len);
            assert!(!r.is_null());
            kore_free_bytes(out, len);
            kore_block_free(b);

            let (mut dl, mut db) = (0u64, 0u64);
            assert_eq!(kore_block_strdict_info(r, 0, &mut dl, &mut db), 1);
            assert_eq!((dl, db), (4, bytes.len() as u64));
            let mut got_codes = vec![0u8; n];
            let mut got_offs = vec![0u32; dl as usize + 1];
            let mut got_bytes = vec![0u8; db as usize];
            assert_eq!(kore_block_get_strdict_v(r, 0, got_codes.as_mut_ptr(), got_offs.as_mut_ptr(), got_bytes.as_mut_ptr()), n as i64);
            assert_eq!(got_codes, codes);
            assert_eq!(got_offs, offs);
            assert_eq!(got_bytes, bytes);
            // the generic string reader sees the same column
            let rows = read_strs(r, 0);
            assert_eq!(rows[0], None);
            assert_eq!(rows[3].as_deref(), Some("caf\u{e9}\u{1f600}"));
            kore_block_free(r);
        }
    }

    #[test]
    fn rejects_invalid_utf8_and_bad_offsets() {
        unsafe {
            let b = kore_block_new();
            let bad = [0xffu8, 0xfe];
            let offs = [0u32, 2];
            let n = cname("s");
            assert_eq!(kore_block_add_str_v(b, n.as_ptr(), offs.as_ptr(), bad.as_ptr(), 2, std::ptr::null(), 1), -1);
            let offs = [0u32, 99];
            assert_eq!(kore_block_add_str_v(b, n.as_ptr(), offs.as_ptr(), bad.as_ptr(), 2, std::ptr::null(), 1), -1);
            kore_block_free(b);
        }
    }
}

#[cfg(test)]
mod hardening_tests {
    use super::*;

    fn last_err() -> Option<String> {
        let p = kore_last_error();
        if p.is_null() { None } else { Some(unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()) }
    }

    /// Every export in the source, in order, with the text of its body.
    fn export_names(src: &str) -> Vec<String> {
        let mut v = Vec::new();
        let mut rest = src;
        let key = "extern \"C\" fn ";
        while let Some(i) = rest.find(key) {
            let after = &rest[i + key.len()..];
            let end = after.find('(').unwrap();
            // only count real exports (preceded by #[no_mangle]) - checked below
            v.push(after[..end].to_string());
            rest = &after[end..];
        }
        v
    }

    fn production_src() -> &'static str {
        let s = include_str!("lib.rs");
        &s[..s.find("#[cfg(test)]\nmod native_column_tests").or_else(|| s.find("#[cfg(test)]\r\nmod native_column_tests")).unwrap()]
    }

    #[test]
    fn e1_every_export_is_guarded() {
        let src = production_src();
        let names = export_names(src);
        assert_eq!(names.len(), 81, "export count");
        assert_eq!(src.matches("#[no_mangle]").count(), 81, "no_mangle count");
        for n in &names {
            assert!(src.contains(&format!("ffi_guard(\"{}\"", n)), "export {} is not guarded", n);
        }
        // one guard call per export (+ none elsewhere)
        assert_eq!(src.matches("ffi_guard(\"").count(), 81);
    }

    /// Call all 81 exports with null/zero arguments while every guard is forced to panic.
    #[test]
    fn e2_forced_panic_returns_error_not_abort() {
        FORCE_PANIC.with(|c| c.set(true));
        let mut checked = 0;
        let mut chk = |name: &str, ok: bool| {
            assert!(ok, "{}: wrong default under panic", name);
            FORCE_PANIC.with(|c| c.set(false));
            let e = last_err().unwrap_or_default();
            FORCE_PANIC.with(|c| c.set(true));
            assert!(e.starts_with(&format!("panic in {}:", name)), "{}: error was {:?}", name, e);
            checked += 1;
        };
        unsafe {
            chk("kore_last_error", kore_last_error().is_null());
            chk("kore_block_new", kore_block_new().is_null());
            chk("kore_block_free", { kore_block_free(std::ptr::null_mut()); true });
            chk("kore_block_num_rows", kore_block_num_rows(std::ptr::null_mut()) == 0);
            chk("kore_block_num_cols", kore_block_num_cols(std::ptr::null_mut()) == 0);
            chk("kore_block_add_f64", kore_block_add_f64(std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), 0) == -1);
            chk("kore_block_add_i64", kore_block_add_i64(std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), 0) == -1);
            chk("kore_block_add_str", kore_block_add_str(std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), 0) == -1);
            chk("kore_block_get_f64", kore_block_get_f64(std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), 0) == -1);
            chk("kore_block_get_str", kore_block_get_str(std::ptr::null_mut(), std::ptr::null_mut(), 0).is_null());
            chk("kore_hash_join", kore_hash_join(std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), 0).is_null());
            chk("kore_model_new", kore_model_new(0, 0, 0).is_null());
            chk("kore_model_free", { kore_model_free(std::ptr::null_mut()); true });
            chk("kore_model_fit", kore_model_fit(std::ptr::null_mut(), std::ptr::null_mut(), 0, 0, std::ptr::null_mut()) == -1);
            chk("kore_model_predict", kore_model_predict(std::ptr::null_mut(), std::ptr::null_mut(), 0, 0, std::ptr::null_mut()) == -1);
            chk("kore_session_new", kore_session_new().is_null());
            chk("kore_session_free", { kore_session_free(std::ptr::null_mut()); true });
            chk("kore_session_load_csv", kore_session_load_csv(std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) == -1);
            chk("kore_session_load_kore", kore_session_load_kore(std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) == -1);
            chk("kore_session_save_kore", kore_session_save_kore(std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) == -1);
            chk("kore_session_load_parquet", kore_session_load_parquet(std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) == -1);
            chk("kore_session_register_block", kore_session_register_block(std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) == -1);
            chk("kore_session_query", kore_session_query(std::ptr::null_mut(), std::ptr::null_mut()).is_null());
            chk("kore_session_row_count", kore_session_row_count(std::ptr::null_mut(), std::ptr::null_mut()) == -1);
            chk("kore_free_string", { kore_free_string(std::ptr::null_mut()); true });
            chk("kore_write_file", kore_write_file(std::ptr::null_mut(), std::ptr::null_mut()) == -1);
            chk("kore_read_file", kore_read_file(std::ptr::null_mut()).is_null());
            chk("kore_write_bytes", kore_write_bytes(std::ptr::null_mut(), std::ptr::null_mut()).is_null());
            chk("kore_read_bytes", kore_read_bytes(std::ptr::null_mut(), 0).is_null());
            chk("kore_encrypt_bytes", kore_encrypt_bytes(std::ptr::null_mut(), 0, std::ptr::null_mut(), 0, std::ptr::null_mut()).is_null());
            chk("kore_decrypt_bytes", kore_decrypt_bytes(std::ptr::null_mut(), 0, std::ptr::null_mut(), 0, std::ptr::null_mut()).is_null());
            chk("kore_version_append", kore_version_append(std::ptr::null_mut(), 0, std::ptr::null_mut(), 0, 0, std::ptr::null_mut()).is_null());
            chk("kore_version_select", kore_version_select(std::ptr::null_mut(), 0, 0, std::ptr::null_mut()).is_null());
            chk("kore_read_bytes_columns", kore_read_bytes_columns(std::ptr::null_mut(), 0, std::ptr::null_mut(), 0).is_null());
            chk("kore_write_bytes_groups", kore_write_bytes_groups(std::ptr::null_mut(), 0, std::ptr::null_mut()).is_null());
            chk("kore_write_kore3_payload", kore_write_kore3_payload(std::ptr::null_mut(), 3, std::ptr::null_mut()).is_null());
            chk("kore_rowgroup_count", kore_rowgroup_count(std::ptr::null_mut(), 0) == -1);
            chk("kore_rowgroup_matching", kore_rowgroup_matching(std::ptr::null_mut(), 0, std::ptr::null_mut(), 0.0, 0.0, 0) == -1);
            chk("kore_read_bytes_where", kore_read_bytes_where(std::ptr::null_mut(), 0, std::ptr::null_mut(), 0, std::ptr::null_mut(), 0.0, 0.0, 0).is_null());
            chk("kore_free_bytes", { kore_free_bytes(std::ptr::null_mut(), 0); true });
            chk("kore_crc32", kore_crc32(std::ptr::null_mut(), 0) == 0);
            chk("kore_block_export_fixed", kore_block_export_fixed(std::ptr::null_mut(), 0, std::ptr::null_mut(), 0, std::ptr::null_mut(), 0, std::ptr::null_mut()) == -1);
            chk("kore_block_export_str", kore_block_export_str(std::ptr::null_mut(), 0, std::ptr::null_mut(), std::ptr::null_mut(), 0, std::ptr::null_mut(), 0, std::ptr::null_mut()) == -1);
            chk("kore_block_add_fixed_arrow", kore_block_add_fixed_arrow(std::ptr::null_mut(), std::ptr::null_mut(), 0, std::ptr::null_mut(), std::ptr::null_mut(), 0, 0) == -1);
            chk("kore_block_add_str_arrow", kore_block_add_str_arrow(std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), 0, std::ptr::null_mut(), 0, 0) == -1);
            chk("kore_block_add_str_nul", kore_block_add_str_nul(std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), 0, 0) == -1);
            chk("kore_block_append_columns", kore_block_append_columns(std::ptr::null_mut(), std::ptr::null_mut()) == -1);
            chk("kore_block_col_name", kore_block_col_name(std::ptr::null_mut(), 0).is_null());
            chk("kore_block_add_f64_v", kore_block_add_f64_v(std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), 0) == -1);
            chk("kore_block_add_i64_v", kore_block_add_i64_v(std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), 0) == -1);
            chk("kore_block_add_bool_v", kore_block_add_bool_v(std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), 0) == -1);
            chk("kore_block_add_str_v", kore_block_add_str_v(std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), 0, std::ptr::null_mut(), 0) == -1);
            chk("kore_block_get_f64_v", kore_block_get_f64_v(std::ptr::null_mut(), 0, std::ptr::null_mut(), std::ptr::null_mut(), 0) == -1);
            chk("kore_block_get_i64_v", kore_block_get_i64_v(std::ptr::null_mut(), 0, std::ptr::null_mut(), std::ptr::null_mut(), 0) == -1);
            chk("kore_block_get_bool_v", kore_block_get_bool_v(std::ptr::null_mut(), 0, std::ptr::null_mut(), std::ptr::null_mut(), 0) == -1);
            chk("kore_block_str_bytes", kore_block_str_bytes(std::ptr::null_mut(), 0) == -1);
            chk("kore_block_get_str_v", kore_block_get_str_v(std::ptr::null_mut(), 0, std::ptr::null_mut(), std::ptr::null_mut(), 0, std::ptr::null_mut()) == -1);
            chk("kore_block_add_strdict_v", kore_block_add_strdict_v(std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), 0, std::ptr::null_mut(), std::ptr::null_mut(), 0, 0) == -1);
            chk("kore_block_strdict_info", kore_block_strdict_info(std::ptr::null_mut(), 0, std::ptr::null_mut(), std::ptr::null_mut()) == -1);
            chk("kore_block_get_strdict_v", kore_block_get_strdict_v(std::ptr::null_mut(), 0, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) == -1);
            chk("kore_block_col_type", kore_block_col_type(std::ptr::null_mut(), 0) == -1);
            chk("kore_block_get_i64", kore_block_get_i64(std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), 0) == -1);
            chk("kore_write_table", kore_write_table(std::ptr::null_mut(), 0, std::ptr::null_mut()).is_null());
            chk("kore_read_table", kore_read_table(std::ptr::null_mut(), 0, std::ptr::null_mut(), 0).is_null());
            chk("kore_encode_block", kore_encode_block(std::ptr::null(), 0).is_null());
            chk("kore_encode_str_arrow", kore_encode_str_arrow(std::ptr::null(), std::ptr::null(), std::ptr::null(), 0, std::ptr::null(), 0, 0, 0).is_null());
            chk("kore_encode_str_nul", kore_encode_str_nul(std::ptr::null(), std::ptr::null(), 0, 0, 0).is_null());
            chk("kore_encoded_head", kore_encoded_head(std::ptr::null(), 0, std::ptr::null_mut()).is_null());
            chk("kore_encoded_payload", kore_encoded_payload(std::ptr::null(), 0, std::ptr::null_mut()).is_null());
            chk("kore_encoded_free", { kore_encoded_free(std::ptr::null_mut()); true });
            chk("kore_arrow_read", kore_arrow_read(std::ptr::null_mut(), 0, std::ptr::null_mut(), 0, 0).is_null());
            chk("kore_arrow_free", { kore_arrow_free(std::ptr::null_mut()); true });
            chk("kore_arrow_shape", kore_arrow_shape(std::ptr::null_mut(), std::ptr::null_mut()) == -1);
            chk("kore_arrow_take", kore_arrow_take(std::ptr::null_mut()).is_null());
            chk("kore_arrow_column", kore_arrow_column(std::ptr::null_mut(), 0, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) == -1);
            chk("kore_block_dictify", kore_block_dictify(std::ptr::null_mut(), 0, 0) == -1);
            chk("kore_block_strdict32_info", kore_block_strdict32_info(std::ptr::null_mut(), 0, std::ptr::null_mut(), std::ptr::null_mut()) == -1);
            chk("kore_block_get_strdict32_v", kore_block_get_strdict32_v(std::ptr::null_mut(), 0, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) == -1);
            chk("kore_block_add_strdict32_v", kore_block_add_strdict32_v(std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), 0, std::ptr::null_mut(), std::ptr::null_mut(), 0, 0) == -1);
            chk("kore_aggregate_f64", kore_aggregate_f64(std::ptr::null(), 0, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) == -1);
            chk("kore_aggregate_i64", kore_aggregate_i64(std::ptr::null(), 0, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) == -1);
        }
        FORCE_PANIC.with(|c| c.set(false));
        assert_eq!(checked, 81);
    }

    /// E3: a genuine (non-injected) panic inside the model code is contained.
    /// Fitting on 3 features then predicting with 1 feature indexes out of bounds.
    #[test]
    fn e3_real_panic_is_contained() {
        unsafe {
            let x: Vec<f64> = (0..30).map(|i| (i * 7 % 11) as f64).collect();
            let y: Vec<f64> = (0..10).map(|i| (i % 2) as f64).collect();
            let m = kore_model_new(0, 3, 3);
            assert!(!m.is_null());
            assert_eq!(kore_model_fit(m, x.as_ptr(), 10, 3, y.as_ptr()), 0);
            let mut out = vec![0.0f64; 10];
            let r = kore_model_predict(m, x.as_ptr(), 10, 1, out.as_mut_ptr());
            assert_eq!(r, -1);
            let e = last_err().unwrap_or_default();
            assert!(e.starts_with("panic in kore_model_predict:"), "{e}");
            kore_model_free(m);
        }
    }

    // ── E4: header must match the exports ────────────────────────────────────

    const HEADER: &str = include_str!("../include/kore.h");

    fn c_type(t: &str) -> String {
        let t = t.trim();
        if let Some(r) = t.strip_prefix("*const ") {
            let i = c_type(r);
            return if i.contains('*') { format!("{i} const*") } else { format!("const {i}*") };
        }
        if let Some(r) = t.strip_prefix("*mut ") { return format!("{}*", c_type(r)); }
        match t {
            "c_char" => "char", "c_int" => "int", "c_double" => "double", "c_longlong" => "long long",
            "u8" => "uint8_t", "u16" => "uint16_t", "u32" => "uint32_t", "u64" => "uint64_t",
            "i8" => "int8_t", "i16" => "int16_t", "i32" => "int32_t", "i64" => "int64_t",
            "usize" => "size_t", "f64" => "double", other => other,
        }.to_string()
    }

    /// (name, [param c types], return c type) for every export in the Rust source.
    fn rust_exports() -> Vec<(String, Vec<String>, String)> {
        let src = production_src().replace("\r\n", "\n");
        let mut v = Vec::new();
        for chunk in src.split("#[no_mangle]\n").skip(1) {
            let at = chunk.find("extern \"C\" fn ").unwrap() + "extern \"C\" fn ".len();
            let rest = &chunk[at..];
            let name = rest[..rest.find('(').unwrap()].to_string();
            let open = rest.find('(').unwrap();
            let mut depth = 0; let mut close = 0;
            for (i, ch) in rest[open..].char_indices() {
                if ch == '(' { depth += 1 }
                if ch == ')' { depth -= 1; if depth == 0 { close = open + i; break; } }
            }
            let params: Vec<String> = rest[open + 1..close].split(',').map(|p| p.trim()).filter(|p| !p.is_empty())
                .map(|p| c_type(p.split_once(':').unwrap().1)).collect();
            let tail = &rest[close + 1..rest.find('{').unwrap()];
            let ret = tail.trim().strip_prefix("->").map(|r| c_type(r)).unwrap_or_else(|| "void".into());
            v.push((name, params, ret));
        }
        v
    }

    /// (name, [param c types], return c type) for every prototype in kore.h.
    fn header_protos() -> Vec<(String, Vec<String>, String)> {
        let mut v = Vec::new();
        let mut text = String::new();
        let mut in_comment = false;
        for line in HEADER.lines() {
            let l = line.trim();
            if in_comment { if l.contains("*/") { in_comment = false; } continue; }
            if l.starts_with("/*") { if !l.contains("*/") { in_comment = true; } continue; }
            if l.starts_with('#') || l.starts_with("typedef") || l.starts_with("extern") || l == "}" || l.is_empty() { continue; }
            text.push_str(l); text.push(' ');
        }
        for proto in text.split(';').map(|p| p.trim()).filter(|p| !p.is_empty()) {
            let open = proto.find('(').unwrap();
            let head = proto[..open].trim();
            let split = head.rfind(|c: char| c == ' ' || c == '*').unwrap();
            let name = head[split + 1..].to_string();
            let ret = head[..split + 1].trim().replace(" *", "*").to_string();
            let args = proto[open + 1..proto.rfind(')').unwrap()].trim();
            let params: Vec<String> = if args == "void" { vec![] } else {
                args.split(',').map(|a| {
                    let a = a.trim();
                    // drop the trailing parameter name
                    let cut = a.rfind(|c: char| c == ' ' || c == '*').unwrap();
                    a[..cut + 1].trim().replace(" *", "*").to_string()
                }).collect()
            };
            v.push((name, params, ret));
        }
        v
    }

    #[test]
    fn e4_header_matches_exports() {
        let r = rust_exports();
        let h = header_protos();
        assert_eq!(r.len(), 81);
        assert_eq!(h.len(), 81, "header declares {} functions", h.len());
        let names = |v: &Vec<(String, Vec<String>, String)>| {
            let mut n: Vec<String> = v.iter().map(|x| x.0.clone()).collect(); n.sort(); n
        };
        assert_eq!(names(&r), names(&h));
        for (n, p, ret) in &r {
            let (_, hp, hret) = h.iter().find(|x| &x.0 == n).unwrap();
            assert_eq!(p, hp, "params of {n}");
            assert_eq!(ret, hret, "return of {n}");
        }
        let hdr = HEADER.replace("\r\n", "\n");
        assert_eq!(hdr.matches("#ifndef KORE_H").count(), 1);
        assert_eq!(hdr.matches("#define KORE_H").count(), 1);
        let end = hdr.rfind("#endif").unwrap();
        let tail = &hdr[end..];
        assert!(tail.trim_end().ends_with("#endif /* KORE_H */") || tail.trim_end() == "#endif", "tail: {tail}");
        assert_eq!(hdr.matches("#endif /* KORE_H */").count(), 1);
        assert!(hdr[end..].lines().skip(1).all(|l| l.trim().is_empty()), "content after final #endif");
    }

    /// E5: kore.h must compile cleanly as C (and C++) with warnings as errors.
    /// Uses gcc, clang or cl if found on PATH; reports "skipped" if none exists.
    #[test]
    fn e5_header_compiles_as_c() {
        use std::process::Command;
        let dir = std::env::temp_dir().join(format!("kore_h_check_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // header included twice: the include guard must hold
        std::fs::write(dir.join("t.c"), "#include \"kore.h\"\n#include \"kore.h\"\nint main(void){return 0;}\n").unwrap();
        let inc = concat!(env!("CARGO_MANIFEST_DIR"), "/include");
        let mut ran = false;
        for cc in ["gcc", "clang"] {
            if Command::new(cc).arg("--version").output().is_err() { continue; }
            for (lang, std) in [("c", "-std=c99"), ("c++", "-std=c++11")] {
                let o = Command::new(cc).current_dir(&dir)
                    .args(["-fsyntax-only", "-Wall", "-Wextra", "-Werror", "-pedantic", std, "-x", lang, "-I", inc, "t.c"])
                    .output().unwrap();
                assert!(o.status.success(), "{cc} {lang}: {}", String::from_utf8_lossy(&o.stderr));
            }
            ran = true; break;
        }
        if !ran && Command::new("cl").arg("/?").output().is_ok() {
            for lang in ["/TC", "/TP"] {
                let o = Command::new("cl").current_dir(&dir)
                    .args(["/nologo", "/W4", "/WX", "/c", lang, &format!("/I{inc}"), "t.c"]).output().unwrap();
                assert!(o.status.success(), "cl {lang}: {}", String::from_utf8_lossy(&o.stdout));
            }
            ran = true;
        }
        let _ = std::fs::remove_dir_all(&dir);
        if !ran { eprintln!("e5: no C compiler on PATH; header compile check skipped"); }
    }
}
