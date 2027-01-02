//! Proof-carrying results (docs/DIRECTION.md P1). With `SET evidence = on` (or `KqlContext::set_evidence`) every
//! read-only SELECT / WITH statement leaves an evidence record: engine id, switches that are on, verify mode,
//! dialect, the SQL text, for each input table its source (how it was loaded: kind, location, snapshot id, options,
//! the files read with their row groups / rows, position delete files applied) plus its row count and content hash,
//! and the result hash. `EXPLAIN EVIDENCE <query>` runs the query and returns the record instead of the rows.
//! A record is a table (`EvidenceRecord::to_block`, columns section / item / key / value) and is stored as a `.kore`
//! file (`SET evidence_dir = '<dir>'`, `save_evidence`); `SELECT * FROM kore_last_evidence()` shows the last one.
//! Replaying a record (load the recorded inputs again, check their files and content hashes, run the SQL, hash) lives
//! where the loaders are: `kore_evidence_replay` in kore-ffi.
//!
//! Hashes (record format `v2`): SHA-256 over an exact encoding. Per column: name (length prefixed) and type tag
//! (int, float, bool, text; dictionary text is text). Per cell: a NULL tag, or a value tag and the value: integers
//! and floats as 8 bytes (floats by their bits, with -0.0 stored as 0.0 and every NaN as one NaN), text length
//! prefixed. Rows are hashed one by one; the row digests are fed into the result hash in order when the statement
//! has a top-level ORDER BY, else sorted (a multiset: duplicates count). A float that differs in its last bit (a
//! parallel sum can) gives a different hash.
//!
//! A `v2` record also carries `record_hash` (SHA-256 over all its other fields) and `signature`: `unsigned`, or
//! `hmac-sha256:<hex>` when a key was given (`KqlContext::set_evidence_key`, else the `KORE_EVIDENCE_KEY`
//! environment variable). No key is ever generated, stored or logged. `EvidenceRecord::verify` checks both; `v1`
//! records are still read (`version == 1`, old hashes via `result_hash_for`, no integrity check).
//! What this proves and what it does not: docs/VERIFY_EVIDENCE.md.
use hmac::{Hmac, Mac};
use kore_core::{Column, ColumnData, DataBlock, KoreError};
use sha2::{Digest, Sha256};
use std::cell::Cell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Engine id written into records: `git <sha>` when built with `KORE_GIT_SHA` set, else the crate version.
pub fn engine_id() -> String {
    match option_env!("KORE_GIT_SHA") {
        Some(s) if !s.trim().is_empty() => format!("git {}", s.trim()),
        _ => format!("kore-sql {} (no KORE_GIT_SHA at build time)", env!("CARGO_PKG_VERSION")),
    }
}

/// One object a loader read for a table.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FileEvidence {
    pub key: String,
    pub size: u64,
    pub row_groups: u64,
    pub row_groups_read: u64,
    pub rows_read: u64,
    pub rows_out: u64,
}

/// How a registered table was loaded. `kind`: `csv`, `csv_rfc`, `parquet_file`, `parquet_prefix`, `iceberg`,
/// `kore_file`; a table without a source is `memory` (it cannot be replayed from the record alone).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TableSource {
    pub kind: String,
    pub location: String,
    pub snapshot_id: Option<i64>,
    /// loader options that change the rows (columns, filter, hive partitions, ...), in a fixed order
    pub options: Vec<(String, String)>,
    pub files: Vec<FileEvidence>,
    pub delete_files: Vec<String>,
    pub deleted_positions: u64,
    pub rows_read: u64,
}

impl TableSource {
    pub fn new(kind: &str, location: &str) -> Self {
        TableSource { kind: kind.into(), location: location.into(), ..Default::default() }
    }
    pub fn option(&self, k: &str) -> Option<&str> {
        self.options.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str())
    }
}

/// One input table of a statement.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct InputEvidence {
    pub table: String,
    pub source: TableSource,
    /// rows of the registered table (the statement may read all of them: row range 0..rows)
    pub rows: u64,
    pub content_hash: String,
}

/// The evidence of one statement.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EvidenceRecord {
    /// Record format: 2 (current) or 1 (old, read only).
    pub version: u32,
    pub engine: String,
    pub switches: String,
    pub verify: String,
    pub dialect: String,
    pub sql: String,
    pub ordered: bool,
    pub result_rows: u64,
    pub result_cols: u64,
    pub result_hash: String,
    pub inputs: Vec<InputEvidence>,
    /// What the self-checking mode did for this result (v2): `verified`, `shape_only` (LIMIT without ORDER BY: row
    /// values not compared), `mismatch_reference_returned`, `not_verified_off`, `not_verified_not_sampled`,
    /// `not_verified_ineligible`.
    pub verification: String,
    /// SHA-256 over every other field except `signature` (v2).
    pub record_hash: String,
    /// `unsigned` or `hmac-sha256:<hex>`.
    pub signature: String,
}

/// Whether the MAC of a record was checked.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SignatureStatus {
    /// The record carries no MAC.
    Unsigned,
    /// The MAC matches the key.
    Valid,
    /// The record carries a MAC but no key was given, so it was not checked.
    NotChecked,
}

/// Outcome of `EvidenceRecord::verify`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Verification {
    pub version: u32,
    /// `record_hash` was present and matches (never for v1).
    pub integrity: bool,
    pub signature: SignatureStatus,
}

/// `KORE_EVIDENCE_KEY`, when set and not empty.
pub fn env_key() -> Option<Vec<u8>> {
    std::env::var_os("KORE_EVIDENCE_KEY").map(|v| v.into_encoded_bytes()).filter(|v| !v.is_empty())
}

// ---- hashing ----

fn splitmix64(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

// v1 hashes: kept only to read and re-check old records (not cryptographic).
struct Fnv(u64);
impl Fnv {
    fn new() -> Self {
        Fnv(0xcbf2_9ce4_8422_2325)
    }
    #[inline]
    fn bytes(&mut self, b: &[u8]) {
        for &x in b {
            self.0 ^= x as u64;
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
}

fn enc_int(h: &mut Fnv, i: i64) {
    h.bytes(b"I");
    h.bytes(&i.to_le_bytes());
}

fn enc_cell(h: &mut Fnv, c: &ColumnData, r: usize) {
    match c {
        ColumnData::Int64(v) => match v[r] {
            Some(i) => enc_int(h, i),
            None => h.bytes(b"N"),
        },
        ColumnData::Float64(v) => match v[r] {
            None => h.bytes(b"N"),
            Some(f) if f.is_nan() => h.bytes(b"FNaN"),
            Some(f) if f.fract() == 0.0 && f.abs() < 9_007_199_254_740_992.0 => enc_int(h, f as i64),
            Some(f) if f.is_infinite() => h.bytes(if f > 0.0 { b"F+inf" } else { b"F-inf" }),
            Some(f) => {
                h.bytes(b"F");
                h.bytes(format!("{f:.12e}").as_bytes());
            }
        },
        ColumnData::Bool(v) => match v[r] {
            Some(b) => h.bytes(if b { b"B1" } else { b"B0" }),
            None => h.bytes(b"N"),
        },
        _ => match c.get_str(r) {
            Some(s) => {
                h.bytes(b"S");
                h.bytes(&(s.len() as u64).to_le_bytes());
                h.bytes(s.as_bytes());
            }
            None => h.bytes(b"N"),
        },
    }
}

fn row_hashes(b: &DataBlock) -> Vec<u64> {
    (0..b.num_rows)
        .map(|r| {
            let mut h = Fnv::new();
            for c in &b.columns {
                enc_cell(&mut h, &c.data, r);
            }
            splitmix64(h.0)
        })
        .collect()
}

fn result_hash_v1(b: &DataBlock, ordered: bool) -> String {
    let rh = row_hashes(b);
    let (x, y) = if ordered {
        let mut a = 0x1234_5678_9abc_def0u64;
        let mut c = 0x0fed_cba9_8765_4321u64;
        for &h in &rh {
            a = splitmix64(a.rotate_left(7) ^ h);
            c = splitmix64(c ^ h.rotate_left(29)).wrapping_add(a);
        }
        (a, c)
    } else {
        let mut s = 0u64;
        let mut x = 0u64;
        for &h in &rh {
            s = s.wrapping_add(splitmix64(h));
            x ^= splitmix64(h ^ 0x5bd1_e995_5bd1_e995);
        }
        (s, x)
    };
    let tag = if ordered { 1u64 } else { 2 };
    let a = splitmix64(x ^ splitmix64(tag ^ (b.columns.len() as u64) << 8 ^ (b.num_rows as u64) << 20));
    let c = splitmix64(y ^ splitmix64(a));
    format!("{a:016x}{c:016x}")
}

fn content_hash_v1(b: &DataBlock) -> String {
    let mut h = Fnv::new();
    for c in &b.columns {
        h.bytes(c.name.to_ascii_lowercase().as_bytes());
        h.bytes(b"\0");
    }
    let names = splitmix64(h.0);
    let r = result_hash_v1(b, true);
    format!("{}{:016x}", &r[..16], splitmix64(names ^ u64::from_str_radix(&r[16..], 16).unwrap_or(0)))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn put_bytes(h: &mut Sha256, b: &[u8]) {
    h.update((b.len() as u64).to_le_bytes());
    h.update(b);
}

fn type_tag(c: &ColumnData) -> u8 {
    match c {
        ColumnData::Int64(_) => b'i',
        ColumnData::Float64(_) => b'f',
        ColumnData::Bool(_) => b'b',
        _ => b's',
    }
}

fn put_cell(h: &mut Sha256, c: &ColumnData, r: usize) {
    const NULL: [u8; 1] = [0];
    const VALUE: [u8; 1] = [1];
    match c {
        ColumnData::Int64(v) => match v[r] {
            Some(i) => {
                h.update(VALUE);
                h.update(i.to_le_bytes());
            }
            None => h.update(NULL),
        },
        ColumnData::Float64(v) => match v[r] {
            Some(f) => {
                let bits = if f.is_nan() {
                    0x7ff8_0000_0000_0000
                } else if f == 0.0 {
                    0
                } else {
                    f.to_bits()
                };
                h.update(VALUE);
                h.update(bits.to_le_bytes());
            }
            None => h.update(NULL),
        },
        ColumnData::Bool(v) => match v[r] {
            Some(b) => {
                h.update(VALUE);
                h.update([b as u8]);
            }
            None => h.update(NULL),
        },
        _ => match c.get_str(r) {
            Some(s) => {
                h.update(VALUE);
                put_bytes(h, s.as_bytes());
            }
            None => h.update(NULL),
        },
    }
}

fn table_hash(domain: &str, b: &DataBlock, ordered: bool) -> String {
    let mut rows: Vec<[u8; 32]> = (0..b.num_rows)
        .map(|r| {
            let mut h = Sha256::new();
            for c in &b.columns {
                put_cell(&mut h, &c.data, r);
            }
            h.finalize().into()
        })
        .collect();
    if !ordered {
        rows.sort_unstable();
    }
    let mut h = Sha256::new();
    put_bytes(&mut h, domain.as_bytes());
    h.update([ordered as u8]);
    h.update((b.columns.len() as u64).to_le_bytes());
    h.update((b.num_rows as u64).to_le_bytes());
    for c in &b.columns {
        put_bytes(&mut h, c.name.as_bytes());
        h.update([type_tag(&c.data)]);
    }
    for r in &rows {
        h.update(r);
    }
    hex(&h.finalize())
}

/// Result hash of `b` (v2, see the module comment): 64 hex digits.
pub fn result_hash(b: &DataBlock, ordered: bool) -> String {
    table_hash("kore-evidence/v2/result", b, ordered)
}

/// Content hash of a registered table (v2): column names, types and every row, in order.
pub fn content_hash(b: &DataBlock) -> String {
    table_hash("kore-evidence/v2/content", b, true)
}

/// `result_hash` as a record of format `version` computes it.
pub fn result_hash_for(version: u32, b: &DataBlock, ordered: bool) -> String {
    if version == 1 {
        result_hash_v1(b, ordered)
    } else {
        result_hash(b, ordered)
    }
}

/// `content_hash` as a record of format `version` computes it.
pub fn content_hash_for(version: u32, b: &DataBlock) -> String {
    if version == 1 {
        content_hash_v1(b)
    } else {
        content_hash(b)
    }
}

// ---- state ----

thread_local! {
    /// statements nested inside a recorded one (views, CTAS, the verify reference run) are not recorded
    static DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// Shared by clones of a context.
#[derive(Default)]
pub struct EvidenceState {
    on: AtomicBool,
    seq: AtomicU64,
    dir: Mutex<Option<PathBuf>>,
    last: Mutex<Option<EvidenceRecord>>,
    /// table name -> (Arc address, rows, content hash)
    hashes: Mutex<HashMap<String, (usize, usize, String)>>,
    /// signing key given by the caller (never written anywhere)
    key: Mutex<Option<Vec<u8>>>,
}

impl crate::KqlContext {
    /// Key used to sign evidence records with HMAC-SHA256; `None` = fall back to `KORE_EVIDENCE_KEY`, else records
    /// are `unsigned`. An empty key is an error. Deliberately not a SQL `SET`: statement text is recorded.
    pub fn set_evidence_key(&self, key: Option<&[u8]>) -> Result<(), KoreError> {
        if key.is_some_and(|k| k.is_empty()) {
            return Err(KoreError::InvalidArgument("evidence key is empty".into()));
        }
        *self.evidence_state().key.lock().unwrap() = key.map(<[u8]>::to_vec);
        Ok(())
    }
}

impl EvidenceState {
    pub(crate) fn on(&self) -> bool {
        self.on.load(Ordering::Relaxed)
    }
    pub(crate) fn set_on(&self, on: bool) {
        self.on.store(on, Ordering::Relaxed)
    }
    pub(crate) fn set_dir(&self, d: Option<PathBuf>) {
        *self.dir.lock().unwrap() = d;
    }
    pub(crate) fn dir(&self) -> Option<PathBuf> {
        self.dir.lock().unwrap().clone()
    }
    pub(crate) fn last(&self) -> Option<EvidenceRecord> {
        self.last.lock().unwrap().clone()
    }
}

/// SELECT / WITH statements (read-only) are recorded.
fn recordable(sql: &str) -> bool {
    let u = sql.trim_start().trim_start_matches('(').trim_start();
    let w: String = u.chars().take(6).collect::<String>().to_ascii_uppercase();
    (w.starts_with("SELECT") || w.starts_with("WITH")) && !is_last_evidence_query(sql)
}

pub(crate) fn is_last_evidence_query(sql: &str) -> bool {
    if sql.len() > 80 {
        return false;
    }
    let t: String = sql.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_uppercase();
    t.trim_end_matches(';').trim() == "SELECT * FROM KORE_LAST_EVIDENCE()"
}

/// `EXPLAIN EVIDENCE <query>` -> the query.
pub(crate) fn explain_evidence_inner(sql: &str) -> Option<&str> {
    let t = sql.trim_start();
    if t.len() < 17 || !t.as_bytes()[..7].eq_ignore_ascii_case(b"EXPLAIN") {
        return None;
    }
    let rest = t[7..].trim_start();
    if rest.len() < 8 || !rest.is_char_boundary(8) || !rest[..8].eq_ignore_ascii_case("EVIDENCE") {
        return None;
    }
    let q = &rest[8..];
    if !q.starts_with(|c: char| c.is_whitespace() || c == '(') {
        return None;
    }
    Some(q.trim())
}

/// Run `run` (the statement), recording evidence when the mode is on or `force`.
pub(crate) fn run(
    ctx: &crate::KqlContext,
    sql: &str,
    force: bool,
    run: impl FnOnce() -> Result<DataBlock, KoreError>,
) -> Result<DataBlock, KoreError> {
    let st = ctx.evidence_state();
    if !(force || st.on()) || DEPTH.with(|d| d.get()) > 0 || !recordable(sql) {
        return run();
    }
    DEPTH.with(|d| d.set(d.get() + 1));
    struct Down;
    impl Drop for Down {
        fn drop(&mut self) {
            DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
        }
    }
    let down = Down;
    let res = run();
    drop(down);
    // a failed statement has no evidence: the previous record must not pass for its own
    let block = res.inspect_err(|_| *st.last.lock().unwrap() = None)?;
    let rec = build(ctx, sql, &block);
    if let Some(dir) = st.dir() {
        let n = st.seq.fetch_add(1, Ordering::Relaxed);
        let stamp =
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let path = dir.join(format!("evidence_{stamp}_{n:06}_{}.kore", &rec.result_hash[..8]));
        save(&rec, &path)?;
    }
    *st.last.lock().unwrap() = Some(rec);
    Ok(block)
}

/// Identifier words of `sql`, lower case (quotes removed).
fn words(sql: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in sql.chars() {
        if ch.is_alphanumeric() || ch == '_' || ch == '$' || ch == '.' {
            cur.push(ch);
        } else if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    let mut v: Vec<String> = Vec::new();
    for w in out {
        // `db.table` and `t.col`: every part may be a table name
        for p in w.split('.') {
            if !p.is_empty() {
                v.push(p.to_lowercase());
            }
        }
    }
    v.sort();
    v.dedup();
    v
}

/// Registered tables the statement names (views expanded).
fn inputs_of(ctx: &crate::KqlContext, sql: &str) -> Vec<String> {
    let names = ctx.table_names();
    let by_lower: HashMap<String, &String> = names.iter().map(|n| (n.to_lowercase(), n)).collect();
    let mut found: Vec<String> = Vec::new();
    let mut todo = vec![sql.to_string()];
    let mut seen_views: Vec<String> = Vec::new();
    while let Some(s) = todo.pop() {
        for w in words(&s) {
            if let Some(n) = by_lower.get(&w) {
                if !found.contains(n) {
                    found.push((*n).clone());
                }
            } else if let Some(v) = ctx.view_sql(&w) {
                if !seen_views.contains(&w) {
                    seen_views.push(w);
                    todo.push(v.clone());
                }
            }
        }
    }
    found.sort();
    found
}

fn build(ctx: &crate::KqlContext, sql: &str, block: &DataBlock) -> EvidenceRecord {
    let ordered = crate::selfcheck::order_shape(sql, ctx).0;
    let st = ctx.evidence_state();
    let mut inputs = Vec::new();
    for t in inputs_of(ctx, sql) {
        let Some((_, _, arc)) = ctx.laws_table_entry(&t) else { continue };
        let key = (Arc::as_ptr(arc) as usize, arc.num_rows);
        let cached = st.hashes.lock().unwrap().get(&t).filter(|c| (c.0, c.1) == key).map(|c| c.2.clone());
        let h = match cached {
            Some(h) => h,
            None => {
                let h = content_hash(arc);
                st.hashes.lock().unwrap().insert(t.clone(), (key.0, key.1, h.clone()));
                h
            }
        };
        let source = ctx.table_source(&t).cloned().unwrap_or_else(|| TableSource::new("memory", ""));
        inputs.push(InputEvidence { table: t, source, rows: arc.num_rows as u64, content_hash: h });
    }
    let mut rec = EvidenceRecord {
        version: 2,
        engine: engine_id(),
        switches: crate::testing::active_switches(),
        verify: ctx.verify_mode().label(),
        dialect: format!(
            "dquote={};sf={}",
            if ctx.dquote_strings() { "string" } else { "identifier" },
            if ctx.sf_dialect() { "on" } else { "off" }
        ),
        sql: sql.to_string(),
        ordered,
        result_rows: block.num_rows as u64,
        result_cols: block.columns.len() as u64,
        result_hash: result_hash(block, ordered),
        inputs,
        verification: crate::selfcheck::last_outcome().into(),
        record_hash: String::new(),
        signature: String::new(),
    };
    let key = st.key.lock().unwrap().clone().or_else(env_key);
    rec.seal(key.as_deref());
    rec
}

// ---- record <-> table ----

impl EvidenceRecord {
    fn rows(&self) -> Vec<[String; 4]> {
        let old = self.version == 1;
        let mut rows: Vec<[String; 4]> = Vec::new();
        let mut put = |s: &str, i: &str, k: &str, v: String| rows.push([s.into(), i.into(), k.into(), v]);
        put("record", "", "format", if old { "kore-evidence v1" } else { "kore-evidence v2" }.into());
        put("record", "", "engine", self.engine.clone());
        put("record", "", "switches", self.switches.clone());
        put("record", "", "verify", self.verify.clone());
        put("record", "", "dialect", self.dialect.clone());
        put("record", "", "sql", self.sql.clone());
        put("record", "", "ordered", self.ordered.to_string());
        put("record", "", "result_rows", self.result_rows.to_string());
        put("record", "", "result_cols", self.result_cols.to_string());
        put("record", "", "hash_encoding", if old { "v1" } else { "v2" }.into());
        put("record", "", "result_hash", self.result_hash.clone());
        if !old {
            put("record", "", "verification", self.verification.clone());
            put("record", "", "record_hash", self.record_hash.clone());
            put("record", "", "signature", self.signature.clone());
        }
        for inp in &self.inputs {
            let t = inp.table.as_str();
            let s = &inp.source;
            put("input", t, "kind", s.kind.clone());
            put("input", t, "location", s.location.clone());
            put("input", t, "snapshot_id", s.snapshot_id.map(|x| x.to_string()).unwrap_or_default());
            put("input", t, "rows", inp.rows.to_string());
            put("input", t, "row_range", format!("0..{}", inp.rows));
            put("input", t, "content_hash", inp.content_hash.clone());
            put("input", t, "rows_read", s.rows_read.to_string());
            put("input", t, "deleted_positions", s.deleted_positions.to_string());
            put("input", t, "delete_files", s.delete_files.len().to_string());
            for (k, v) in &s.options {
                put("option", t, k, v.clone());
            }
            for f in &s.files {
                put(
                    "file",
                    t,
                    &f.key,
                    format!(
                        "size={};row_groups={};row_groups_read={};rows_read={};rows_out={}",
                        f.size, f.row_groups, f.row_groups_read, f.rows_read, f.rows_out
                    ),
                );
            }
            for d in &s.delete_files {
                put("delete_file", t, d, String::new());
            }
        }
        rows
    }

    /// The record as a table: columns `section`, `item`, `key`, `value` (all text).
    pub fn to_block(&self) -> Result<DataBlock, KoreError> {
        let rows = self.rows();
        let col = |i: usize, name: &str| Column {
            name: name.into(),
            data: ColumnData::Str(rows.iter().map(|r| Some(r[i].clone())).collect()),
        };
        DataBlock::new(vec![col(0, "section"), col(1, "item"), col(2, "key"), col(3, "value")])
    }

    /// Every field except `record_hash` and `signature`, each string length prefixed.
    fn canonical(&self) -> Vec<u8> {
        let rows: Vec<[String; 4]> = self
            .rows()
            .into_iter()
            .filter(|r| !(r[0] == "record" && (r[2] == "record_hash" || r[2] == "signature")))
            .collect();
        let mut out = b"kore-evidence/v2/record".to_vec();
        out.extend_from_slice(&(rows.len() as u64).to_le_bytes());
        for s in rows.iter().flatten() {
            out.extend_from_slice(&(s.len() as u64).to_le_bytes());
            out.extend_from_slice(s.as_bytes());
        }
        out
    }

    /// Set `record_hash` and `signature` from the current fields (v2; a v1 record has neither).
    pub fn seal(&mut self, key: Option<&[u8]>) {
        if self.version == 1 {
            return;
        }
        let bytes = self.canonical();
        self.record_hash = hex(&Sha256::digest(&bytes));
        self.signature = match key.filter(|k| !k.is_empty()) {
            Some(k) => format!("hmac-sha256:{}", hex(&mac(k, &bytes).finalize().into_bytes())),
            None => "unsigned".into(),
        };
    }

    /// Check the record itself (not the result: `verify_result`). With a key, the record must carry a MAC made
    /// with it; unsigned and v1 records are rejected.
    pub fn verify(&self, key: Option<&[u8]>) -> Result<Verification, KoreError> {
        let bad = |m: &str| KoreError::InvalidArgument(format!("evidence verification failed: {m}"));
        if key.is_some_and(|k| k.is_empty()) {
            return Err(bad("the key is empty"));
        }
        match self.version {
            1 if key.is_some() => Err(bad("a v1 record cannot be signed, and a key was given")),
            1 => Ok(Verification { version: 1, integrity: false, signature: SignatureStatus::Unsigned }),
            2 => {
                let bytes = self.canonical();
                if hex(&Sha256::digest(&bytes)) != self.record_hash {
                    return Err(bad("record hash differs: the record was changed"));
                }
                let signature = if self.signature == "unsigned" {
                    if key.is_some() {
                        return Err(bad("the record is unsigned and a key was given"));
                    }
                    SignatureStatus::Unsigned
                } else {
                    let tag = self
                        .signature
                        .strip_prefix("hmac-sha256:")
                        .and_then(unhex32)
                        .ok_or_else(|| bad("malformed signature"))?;
                    match key {
                        Some(k) => {
                            mac(k, &bytes).verify_slice(&tag).map_err(|_| bad("signature does not match"))?;
                            SignatureStatus::Valid
                        }
                        None => SignatureStatus::NotChecked,
                    }
                };
                Ok(Verification { version: 2, integrity: true, signature })
            }
            v => Err(bad(&format!("unknown record version {v}"))),
        }
    }

    /// Check that `block` is the result this record describes.
    pub fn verify_result(&self, block: &DataBlock) -> Result<(), KoreError> {
        if block.num_rows as u64 != self.result_rows
            || block.columns.len() as u64 != self.result_cols
            || result_hash_for(self.version, block, self.ordered) != self.result_hash
        {
            return Err(KoreError::InvalidArgument(
                "evidence verification failed: the result differs from the record".into(),
            ));
        }
        Ok(())
    }

    /// Read a record back from its table (`to_block`). A v2 table must be exactly what `to_block` writes.
    pub fn from_block(b: &DataBlock) -> Result<EvidenceRecord, KoreError> {
        let bad = |m: String| KoreError::InvalidArgument(format!("evidence record: {m}"));
        let col = |n: &str| b.columns.iter().find(|c| c.name == n).ok_or_else(|| bad(format!("no column {n}")));
        let (cs, ci, ck, cv) = (col("section")?, col("item")?, col("key")?, col("value")?);
        let g = |c: &Column, r: usize| c.data.get_str(r).unwrap_or("").to_string();
        let version = match (0..b.num_rows)
            .find(|&r| g(cs, r) == "record" && g(ck, r) == "format")
            .map(|r| g(cv, r))
            .as_deref()
        {
            Some("kore-evidence v1") => 1,
            Some("kore-evidence v2") => 2,
            other => return Err(bad(format!("not a kore-evidence v1 or v2 table (format {other:?})"))),
        };
        let mut rec = EvidenceRecord { version, ..Default::default() };
        let num = |v: &str| v.parse::<u64>().map_err(|_| bad(format!("not a number: {v}")));
        for r in 0..b.num_rows {
            let (s, i, k, v) = (g(cs, r), g(ci, r), g(ck, r), g(cv, r));
            let inp = |rec: &mut EvidenceRecord| -> usize {
                if let Some(p) = rec.inputs.iter().position(|x| x.table == i) {
                    return p;
                }
                rec.inputs.push(InputEvidence { table: i.clone(), ..Default::default() });
                rec.inputs.len() - 1
            };
            match s.as_str() {
                "record" => match k.as_str() {
                    // a v2 record relabelled as v1 must not pass as an old one
                    "verification" | "record_hash" | "signature" if rec.version == 1 => {
                        return Err(bad(format!("v1 record with v2 field {k}")))
                    }
                    "hash_encoding" if rec.version == 1 && v != "v1" => {
                        return Err(bad(format!("v1 record with hash encoding {v}")))
                    }
                    "verification" => rec.verification = v,
                    "record_hash" => rec.record_hash = v,
                    "signature" => rec.signature = v,
                    "engine" => rec.engine = v,
                    "switches" => rec.switches = v,
                    "verify" => rec.verify = v,
                    "dialect" => rec.dialect = v,
                    "sql" => rec.sql = v,
                    "ordered" => rec.ordered = v == "true",
                    "result_rows" => rec.result_rows = num(&v)?,
                    "result_cols" => rec.result_cols = num(&v)?,
                    "result_hash" => rec.result_hash = v,
                    _ => {}
                },
                "input" => {
                    let p = inp(&mut rec);
                    let x = &mut rec.inputs[p];
                    match k.as_str() {
                        "kind" => x.source.kind = v,
                        "location" => x.source.location = v,
                        "snapshot_id" => {
                            x.source.snapshot_id = if v.is_empty() {
                                None
                            } else {
                                Some(v.parse().map_err(|_| bad(format!("snapshot id {v}")))?)
                            }
                        }
                        "rows" => x.rows = num(&v)?,
                        "content_hash" => x.content_hash = v,
                        "rows_read" => x.source.rows_read = num(&v)?,
                        "deleted_positions" => x.source.deleted_positions = num(&v)?,
                        _ => {}
                    }
                }
                "option" => {
                    let p = inp(&mut rec);
                    rec.inputs[p].source.options.push((k, v));
                }
                "delete_file" => {
                    let p = inp(&mut rec);
                    rec.inputs[p].source.delete_files.push(k);
                }
                "file" => {
                    let p = inp(&mut rec);
                    let mut f = FileEvidence { key: k, ..Default::default() };
                    for kv in v.split(';') {
                        let (a, n) = kv.split_once('=').ok_or_else(|| bad(format!("file entry {v}")))?;
                        let n = num(n)?;
                        match a {
                            "size" => f.size = n,
                            "row_groups" => f.row_groups = n,
                            "row_groups_read" => f.row_groups_read = n,
                            "rows_read" => f.rows_read = n,
                            "rows_out" => f.rows_out = n,
                            _ => {}
                        }
                    }
                    rec.inputs[p].source.files.push(f);
                }
                _ => {}
            }
        }
        if rec.version == 1 {
            rec.signature = "unsigned".into();
        } else {
            // unknown, repeated, reordered or derived rows that were edited would otherwise be ignored
            let want = rec.to_block()?;
            let same = b.num_rows == want.num_rows
                && b.columns.len() == want.columns.len()
                && b.columns
                    .iter()
                    .zip(&want.columns)
                    .all(|(x, y)| x.name == y.name && (0..b.num_rows).all(|r| x.data.get_str(r) == y.data.get_str(r)));
            if !same {
                return Err(bad("the table was changed (it is not what the record writes)".into()));
            }
        }
        Ok(rec)
    }
}

fn mac(key: &[u8], bytes: &[u8]) -> Hmac<Sha256> {
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("HMAC takes a key of any length");
    m.update(bytes);
    m
}

/// 64 lower-case hex digits.
fn unhex32(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 || !s.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

/// Write `rec` as a `.kore` table.
pub fn save(rec: &EvidenceRecord, path: &Path) -> Result<(), KoreError> {
    let b = rec.to_block()?;
    kore_store::KoreWriter::write_file(path, &b)?;
    Ok(())
}

/// Read a record from a `.kore` file written by `save`.
pub fn load(path: &Path) -> Result<EvidenceRecord, KoreError> {
    EvidenceRecord::from_block(&kore_store::KoreReader::read_file(path)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn record_round_trip_and_hash_order() {
        let mut ctx = crate::KqlContext::new();
        ctx.register(
            "t",
            DataBlock::new(vec![
                Column { name: "a".into(), data: ColumnData::Int64(vec![Some(1), Some(2), None]) },
                Column { name: "b".into(), data: ColumnData::Float64(vec![Some(0.1 + 0.2), Some(2.0), Some(-0.0)]) },
            ])
            .unwrap(),
        );
        let mut src = TableSource::new("csv", "C:/x/t.csv");
        src.files.push(FileEvidence {
            key: "C:/x/t.csv".into(),
            size: 10,
            rows_read: 3,
            rows_out: 3,
            ..Default::default()
        });
        ctx.set_table_source("t", src.clone());
        let ev = ctx.query("EXPLAIN EVIDENCE select a, b from t order by a").unwrap();
        assert_eq!(ev.columns.len(), 4);
        let rec = ctx.last_evidence().unwrap();
        assert!(rec.ordered);
        assert_eq!(rec.inputs.len(), 1);
        assert_eq!(rec.inputs[0].source, src);
        assert_eq!(EvidenceRecord::from_block(&ev).unwrap(), rec);
        // unordered hash ignores row order, ordered does not
        let a = ctx.query("select a from t order by a").unwrap();
        let b = ctx.query("select a from t order by a desc").unwrap();
        assert_eq!(result_hash(&a, false), result_hash(&b, false));
        assert_ne!(result_hash(&a, true), result_hash(&b, true));
        // off: nothing recorded; a re-registered table loses its source
        ctx.query("SET evidence = off").unwrap();
        ctx.register(
            "t",
            DataBlock::new(vec![Column { name: "a".into(), data: ColumnData::Int64(vec![Some(1)]) }]).unwrap(),
        );
        assert!(ctx.table_source("t").is_none());
        ctx.query("SET evidence = on").unwrap();
        ctx.query("select count(*) from t").unwrap();
        assert_eq!(ctx.last_evidence().unwrap().inputs[0].source.kind, "memory");
        assert_eq!(ctx.query("SELECT * FROM kore_last_evidence()").unwrap().columns.len(), 4);
    }
}
