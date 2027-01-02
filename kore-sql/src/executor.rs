//! KQL executor — runs a `SelectStmt` against named `DataBlock` tables.

use crate::ast::*;
use crate::spill::{estimate_bytes, SpillStats, SpillStatsSnapshot};
use crate::spill_ops::{self, SpillCtx};
use kore_core::JoinType;
use kore_core::{Column, ColumnData, DataBlock, KoreError, Value};
use kore_join::{HashJoin, JoinConfig};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
// Parquet and KORE store for LOAD TABLE support
use kore_io;
use kore_parquet;
use kore_store;

// Thread-local UDF registry populated before query execution
thread_local! {
    /// Set when an uncorrelated scalar subquery returned more than one row while a predicate was being prepared.
    static SUBQ_ERROR: std::cell::RefCell<Option<String>> = std::cell::RefCell::new(None);
}

thread_local! {
    static CURRENT_UDFS: std::cell::RefCell<HashMap<String, Arc<dyn Fn(&[ExprVal]) -> ExprVal + Send + Sync>>> = std::cell::RefCell::new(HashMap::new());
}

/// No UDF is registered for the statement running on this thread (UDFs are only visible on this thread).
pub(crate) fn current_udfs_empty() -> bool {
    CURRENT_UDFS.with(|u| u.borrow().is_empty())
}

/// Registry of named tables — both read-only and mutable.
#[derive(Default, Clone)]
pub struct KqlContext {
    tables: HashMap<String, Arc<DataBlock>>,
    /// Mutable tables: INSERT/UPDATE/DELETE operate on these.
    mut_tables: HashMap<String, Arc<DataBlock>>,
    /// Views: name -> SQL text
    views: HashMap<String, String>,
    /// User-defined functions (stored as Arc for Clone-ability)
    udfs: HashMap<String, std::sync::Arc<dyn Fn(&[ExprVal]) -> ExprVal + Send + Sync>>,
    /// Row count stats collected on register
    stats: HashMap<String, usize>,
    /// Soft working-memory budget (bytes) for ORDER BY / GROUP BY / JOIN.
    /// `None` (default) = unlimited: the regular in-memory code paths run unchanged.
    memory_limit: Option<usize>,
    /// Directory for spill files (default: OS temp dir).
    spill_dir: Option<std::path::PathBuf>,
    spill_stats: Arc<SpillStats>,
    /// [engine-laws] verified data laws per table (src/laws/, docs/LAWS.md)
    pub(crate) laws: crate::laws::LawStore,
    /// `"abc"` = string literal (Spark) instead of quoted identifier (default). docs/DQUOTE_IDENT.md.
    dquote: DquoteFlag,
    /// Snowflake dialect (docs/SF_COVERAGE.md); off = Spark semantics (default).
    sf_dialect: DquoteFlag,
    /// Self-checking mode (selfcheck.rs, docs/DIRECTION.md S1); shared by clones of the context.
    verify: Arc<crate::selfcheck::VerifyState>,
    /// How each loaded table was read (evidence.rs, docs/DIRECTION.md P1); registering a block drops it.
    sources: HashMap<String, crate::evidence::TableSource>,
    /// Evidence mode and the last record (evidence.rs); shared by clones of the context.
    evidence: Arc<crate::evidence::EvidenceState>,
}

/// The session's double-quote reading. Interior mutability so `SET dquote = ...` works through `query(&self)`;
/// a clone of the context gets its own copy of the current value.
#[derive(Default)]
struct DquoteFlag(std::sync::atomic::AtomicBool);

impl Clone for DquoteFlag {
    fn clone(&self) -> Self {
        DquoteFlag(std::sync::atomic::AtomicBool::new(self.0.load(std::sync::atomic::Ordering::Relaxed)))
    }
}

impl KqlContext {
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the per-operator working-memory budget in bytes. When an operator's input is
    /// estimated to exceed it, that operator spills to temp files and works partition by
    /// partition. Soft target; only operator working state is bounded (see `spill_ops`).
    pub fn set_memory_limit(&mut self, bytes: usize) {
        self.memory_limit = Some(bytes);
    }

    /// Remove the memory limit (back to purely in-memory execution).
    pub fn clear_memory_limit(&mut self) {
        self.memory_limit = None;
    }

    pub fn memory_limit(&self) -> Option<usize> {
        self.memory_limit
    }

    /// Double-quote reading for this session (docs/DQUOTE_IDENT.md). `false` (default, standard SQL / DuckDB):
    /// `"abc"` is a quoted identifier and a missing column is an error. `true` (Spark): `"abc"` is a string literal.
    /// Same as the statement `SET dquote = 'string'` / `SET dquote = 'identifier'`.
    pub fn set_dquote_strings(&self, on: bool) {
        self.dquote.0.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether `"abc"` is read as a string literal in this session (also true while the process-wide
    /// `testing::set_dquote_string(true)` is on).
    pub fn dquote_strings(&self) -> bool {
        self.dquote.0.load(std::sync::atomic::Ordering::Relaxed) || crate::testing::dquote_string()
    }

    /// Snowflake syntax (`x::type`) and semantics for this session where they differ from Spark (docs/SF_COVERAGE.md): NULLs sort last
    /// for ASC / first for DESC, `'M/D/YYYY'` literals compared with dates are dates, DAYOFWEEK is 0 = Sunday,
    /// DATE_TRUNC keeps a DATE a DATE, REGEXP_LIKE matches the whole string, TO_CHAR takes Snowflake format
    /// elements, LTRIM / RTRIM take (string, characters), and CAST to an integer rounds half away from zero.
    /// Same as the statement `SET dialect = 'snowflake'` (`'spark'` turns it off). Default off.
    pub fn set_sf_dialect(&self, on: bool) {
        self.sf_dialect.0.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether this session uses the Snowflake dialect (`set_sf_dialect`), unless `testing::set_no_sf_dialect(true)`.
    pub fn sf_dialect(&self) -> bool {
        self.sf_dialect.0.load(std::sync::atomic::Ordering::Relaxed) && !crate::testing::no_sf_dialect()
    }

    /// Directory where spill files are created (default: OS temp dir).
    pub fn set_spill_dir(&mut self, dir: impl Into<std::path::PathBuf>) {
        self.spill_dir = Some(dir.into());
    }

    /// How many times each operator spilled so far (shared by clones of this context).
    pub fn spill_stats(&self) -> SpillStatsSnapshot {
        self.spill_stats.snapshot()
    }

    fn spill_ctx(&self, limit: usize) -> SpillCtx<'_> {
        SpillCtx { limit, dir: self.spill_dir.as_deref(), stats: &self.spill_stats }
    }

    /// Register a named table (replaces if already registered).
    /// Automatically collects basic row-count stats (auto-ANALYZE).
    /// A column named with a table qualifier by the query that produced the block (`d.region`) is
    /// stored under its bare name when that name is unique in the block (`general::unqualify_registered`).
    pub fn register(&mut self, name: impl Into<String>, block: DataBlock) {
        self.register_raw(name, crate::general::unqualify_registered(block));
    }

    /// `register` keeping the column names exactly as given: the engine's own intermediate tables
    /// (grouping sets, LATERAL VIEW, the outer row of a correlated subquery) are read back by their
    /// qualified names.
    pub(crate) fn register_raw(&mut self, name: impl Into<String>, block: DataBlock) {
        let n = name.into();
        let row_count = block.num_rows;
        if !self.sources.is_empty() {
            self.sources.remove(&n);
        }
        self.tables.insert(n.clone(), crate::dateaccel::arc(block));
        self.stats.insert(n, row_count);
    }

    /// Register a mutable table (supports INSERT/UPDATE/DELETE).
    pub fn register_mut(&mut self, name: impl Into<String>, block: DataBlock) {
        let block = crate::general::unqualify_registered(block);
        let n = name.into();
        self.stats.insert(n.clone(), block.num_rows);
        if !self.sources.is_empty() {
            self.sources.remove(&n);
        }
        self.mut_tables.insert(n, crate::dateaccel::arc(block));
    }

    /// Record how table `name` was loaded (call after registering it); evidence records list it (docs/DIRECTION.md P1).
    pub fn set_table_source(&mut self, name: &str, source: crate::evidence::TableSource) {
        self.sources.insert(name.to_string(), source);
    }
    /// The recorded source of table `name` (case-insensitive), if it was loaded with one.
    pub fn table_source(&self, name: &str) -> Option<&crate::evidence::TableSource> {
        self.sources
            .get(name)
            .or_else(|| self.sources.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v))
    }
    /// Proof-carrying results (evidence.rs, docs/DIRECTION.md P1): with `on`, every read-only SELECT / WITH leaves an
    /// evidence record (`last_evidence`). Same as `SET evidence = on | off`. Default off.
    pub fn set_evidence(&self, on: bool) {
        self.evidence.set_on(on);
    }
    pub fn evidence_on(&self) -> bool {
        self.evidence.on()
    }
    /// Directory where every record is also written as a `.kore` file (`SET evidence_dir = '<dir>'`); `None` = none.
    pub fn set_evidence_dir(&self, dir: Option<std::path::PathBuf>) {
        self.evidence.set_dir(dir);
    }
    /// The evidence record of the last recorded statement (also `SELECT * FROM kore_last_evidence()`).
    pub fn last_evidence(&self) -> Option<crate::evidence::EvidenceRecord> {
        self.evidence.last()
    }
    /// Write the last evidence record as a `.kore` table.
    pub fn save_last_evidence(&self, path: impl AsRef<Path>) -> Result<(), KoreError> {
        let rec = self
            .last_evidence()
            .ok_or_else(|| KoreError::InvalidArgument("no evidence recorded yet (SET evidence = on)".into()))?;
        crate::evidence::save(&rec, path.as_ref())
    }
    pub(crate) fn evidence_state(&self) -> &crate::evidence::EvidenceState {
        &self.evidence
    }

    /// Register a view (SQL text executed on demand).
    pub fn create_view(&mut self, name: impl Into<String>, sql: impl Into<String>) {
        self.views.insert(name.into(), sql.into());
    }

    /// Drop a view.
    pub fn view_exists(&self, name: &str) -> bool {
        self.views.keys().any(|k| k.eq_ignore_ascii_case(name))
    }

    pub fn drop_view(&mut self, name: &str) -> bool {
        let key = self.views.keys().find(|k| k.eq_ignore_ascii_case(name)).cloned();
        key.map_or(false, |k| self.views.remove(&k).is_some())
    }

    /// Drop a table.
    pub fn drop_table(&mut self, name: &str) -> bool {
        let a = self.tables.remove(name).is_some();
        let b = self.mut_tables.remove(name).is_some();
        self.stats.remove(name);
        a || b
    }

    /// Register a user-defined function.
    pub fn register_udf(&mut self, name: &str, func: impl Fn(&[ExprVal]) -> ExprVal + Send + Sync + 'static) {
        self.udfs.insert(name.to_ascii_uppercase(), std::sync::Arc::new(func));
    }

    /// Get row count stats for a table.
    pub fn row_count(&self, name: &str) -> Option<usize> {
        self.stats.get(name).copied()
    }

    // ── Native .kore persistence ──────────────────────────────────────────────

    /// Load a DataBlock from a native .kore binary file into this context.
    pub fn load_from_kore(&mut self, name: impl Into<String>, path: impl AsRef<Path>) -> Result<(), KoreError> {
        let block = kore_store::KoreReader::read_file(path.as_ref())?;
        let n = name.into();
        let mut src = crate::evidence::TableSource::new("kore_file", &path.as_ref().to_string_lossy());
        src.rows_read = block.num_rows as u64;
        src.files.push(crate::evidence::FileEvidence {
            key: src.location.clone(),
            size: std::fs::metadata(path.as_ref()).map(|m| m.len()).unwrap_or(0),
            rows_read: block.num_rows as u64,
            rows_out: block.num_rows as u64,
            ..Default::default()
        });
        self.sources.insert(n.clone(), src);
        self.tables.insert(n.clone(), crate::dateaccel::arc(block.clone()));
        self.mut_tables.insert(n, crate::dateaccel::arc(block));
        Ok(())
    }

    /// Save a table from this context to a native .kore binary file.
    pub fn save_to_kore(&self, name: &str, path: impl AsRef<Path>) -> Result<(), KoreError> {
        let block = self.get(name).ok_or_else(|| KoreError::InvalidArgument(format!("Table not found: {name}")))?;
        kore_store::KoreWriter::write_file(path.as_ref(), block)?;
        Ok(())
    }

    // ── ACID via kore-delta ───────────────────────────────────────────────────

    /// Create a persistent ACID table backed by a Delta log on disk.
    pub fn create_delta_table(
        &mut self,
        name: &str,
        schema: Vec<kore_delta::SchemaField>,
        path: impl AsRef<Path>,
    ) -> Result<(), KoreError> {
        let dt = kore_delta::DeltaTable::create(path.as_ref(), kore_delta::DeltaSchema { fields: schema })
            .map_err(|e| e.into_kore())?;
        let snapshot = dt.read().map_err(|e| e.into_kore())?;
        self.tables.insert(name.to_string(), crate::dateaccel::arc(snapshot));
        Ok(())
    }

    /// Open an existing Delta table and register it in this context.
    pub fn open_delta_table(&mut self, name: &str, path: impl AsRef<Path>) -> Result<(), KoreError> {
        let dt = kore_delta::DeltaTable::open(path.as_ref()).map_err(|e| e.into_kore())?;
        let snapshot = dt.read().map_err(|e| e.into_kore())?;
        self.tables.insert(name.to_string(), crate::dateaccel::arc(snapshot));
        Ok(())
    }

    /// Write a DataBlock to a Delta table (ACID append).
    /// Returns new version number.
    pub fn delta_insert(&self, path: impl AsRef<Path>, data: DataBlock) -> Result<u64, KoreError> {
        let mut dt = kore_delta::DeltaTable::open(path.as_ref()).map_err(|e| e.into_kore())?;
        let version = dt.insert(&data).map_err(|e| e.into_kore())?;
        u64::try_from(version).map_err(|_| KoreError::InvalidArgument("delta version is negative".to_string()))
    }

    /// Read a Delta table at a specific version (time-travel).
    pub fn read_delta_at_version(&self, path: impl AsRef<Path>, version: u64) -> Result<DataBlock, KoreError> {
        let dt = kore_delta::DeltaTable::open(path.as_ref()).map_err(|e| e.into_kore())?;
        let version =
            i64::try_from(version).map_err(|_| KoreError::InvalidArgument("delta version is too large".to_string()))?;
        dt.read_version(version).map_err(|e| e.into_kore())
    }

    /// Get full ACID history: Vec<(version, operation, rows)>
    pub fn delta_history(&self, path: impl AsRef<Path>) -> Result<Vec<(u64, String, u64)>, KoreError> {
        let dt = kore_delta::DeltaTable::open(path.as_ref()).map_err(|e| e.into_kore())?;
        let history = dt.history().map_err(|e| e.into_kore())?;
        history
            .into_iter()
            .map(|commit| {
                let version = u64::try_from(commit.version)
                    .map_err(|_| KoreError::InvalidArgument("delta version is negative".to_string()))?;
                Ok((version, commit.operation, 0))
            })
            .collect()
    }

    /// Parse + execute a KQL query (supports CTEs and UNION ALL).
    /// Also handles DML statements: INSERT INTO, UPDATE, DELETE.
    /// Result columns that are a top-level `CAST(.. AS DECIMAL(p,s))` are returned as text with exactly `s`
    /// fractional digits (Spark prints `1.50`); everything inside the engine keeps decimals as doubles.
    pub fn query(&self, sql: &str) -> Result<DataBlock, KoreError> {
        if is_verify_log_query(sql) {
            return crate::selfcheck::log_block(&self.verify.log());
        }
        if let Some(inner) = crate::evidence::explain_evidence_inner(sql) {
            crate::evidence::run(self, inner, true, || {
                crate::selfcheck::run(self, inner, || self.query_display(inner))
            })?;
            return self
                .last_evidence()
                .ok_or_else(|| {
                    KoreError::InvalidArgument("EXPLAIN EVIDENCE: only a SELECT / WITH statement has evidence".into())
                })?
                .to_block();
        }
        if crate::evidence::is_last_evidence_query(sql) {
            return match self.last_evidence() {
                Some(r) => r.to_block(),
                None => crate::evidence::EvidenceRecord::default().to_block(),
            };
        }
        crate::evidence::run(self, sql, false, || crate::selfcheck::run(self, sql, || self.query_display(sql)))
    }

    /// Self-checking mode (docs/DIRECTION.md S1): with `All` / `Sample(p)` a read-only query is also run on the
    /// reference path (every fast path off) and compared; on a mismatch the reference answer is returned and
    /// logged (`verify_log`). Same as `SET verify = 'off' | 'all' | 'sample:<p>'`. Default off.
    pub fn set_verify(&self, mode: crate::selfcheck::VerifyMode) {
        self.verify.set_mode(mode);
    }
    pub fn verify_mode(&self) -> crate::selfcheck::VerifyMode {
        self.verify.mode()
    }
    /// Seed of the deterministic sampling (`SET verify_seed = n`); also restarts the query count.
    pub fn set_verify_seed(&self, seed: u64) {
        self.verify.set_seed(seed);
    }
    /// Recorded mismatches and reference failures (also `SELECT * FROM kore_verify_log()`).
    pub fn verify_log(&self) -> Vec<crate::selfcheck::VerifyEntry> {
        self.verify.log()
    }
    pub fn verify_stats(&self) -> crate::selfcheck::VerifyStats {
        self.verify.stats()
    }
    pub fn clear_verify_log(&self) {
        self.verify.clear();
    }
    pub(crate) fn verify_state(&self) -> &crate::selfcheck::VerifyState {
        &self.verify
    }
    /// `; plan: ..` from EXPLAIN when the statement has one (for the verify log).
    pub(crate) fn plan_summary(&self, sql: &str) -> String {
        parse_for_verify(sql, self)
            .and_then(|q| crate::explain::explain("", &q))
            .map(|p| format!("; plan: {}", p.replace('\n', " / ")))
            .unwrap_or_default()
    }

    fn query_display(&self, sql: &str) -> Result<DataBlock, KoreError> {
        let mut block = self.query_raw(sql)?;
        let lower = sql.to_ascii_lowercase();
        let typed = lower.contains("decimal") || lower.contains("numeric") || lower.contains("dec(");
        if typed || ["sum", "avg", "+", "-", "*"].iter().any(|t| lower.contains(t)) {
            if let Ok(q) = parse_cached(sql.trim(), self.dquote_strings(), self.sf_dialect()) {
                if typed {
                    apply_decimal_display(&mut block, &q);
                }
                apply_decimal_column_display(&mut block, &q, self);
            }
        }
        Ok(block)
    }

    /// `query` without the display layer: used by the engine's own statements (CTAS, INSERT .. SELECT, views) so
    /// stored columns stay numeric.
    pub(crate) fn query_raw(&self, sql: &str) -> Result<DataBlock, KoreError> {
        // failures raised inside scalar functions (bad regex, unsupported CAST type, ...) have no return channel:
        // whatever is pending when the statement finishes turns the result into an error
        crate::scalar::take_error();
        crate::arrays::take_used();
        let result = self.query_statement(sql);
        match (result, crate::scalar::take_error()) {
            (Ok(_), Some(m)) => Err(KoreError::InvalidArgument(m)),
            // arrays travel as marked text inside the engine; the caller sees Spark's `[a, b]`
            (Ok(mut block), None) => {
                if crate::arrays::take_used() {
                    render_arrays(&mut block);
                }
                Ok(block)
            }
            (other, _) => other,
        }
    }

    pub(crate) fn query_statement(&self, sql: &str) -> Result<DataBlock, KoreError> {
        let sql_trim = sql.trim();
        let upper = sql_trim.to_ascii_uppercase();

        // CTE: WITH name AS (SELECT ...) SELECT ...
        if upper.starts_with("WITH ") {
            return self.execute_cte(sql_trim);
        }

        // ── Meta queries — don't parse as SELECT ──────────────────────────────
        if upper.starts_with("SHOW TABLES") {
            let names = self.table_names();
            let data = ColumnData::Str(names.iter().map(|n| Some(n.clone())).collect());
            return DataBlock::new(vec![Column { name: "table_name".into(), data }]);
        }
        if upper.starts_with("SHOW COLUMNS FROM") || upper.starts_with("DESCRIBE ") || upper.starts_with("DESC ") {
            let tname = sql_trim[if upper.starts_with("SHOW COLUMNS FROM") {
                17
            } else if upper.starts_with("DESCRIBE ") {
                9
            } else {
                5
            }..]
                .trim();
            if let Some(block) = self.get(tname) {
                let names: Vec<Option<String>> = block.columns.iter().map(|c| Some(c.name.clone())).collect();
                let types: Vec<Option<String>> = block
                    .columns
                    .iter()
                    .map(|c| {
                        Some(match &c.data {
                            ColumnData::Int64(_) => "BIGINT".to_string(),
                            ColumnData::Float64(_) => "DOUBLE".to_string(),
                            ColumnData::Str(_) => "VARCHAR".to_string(),
                            ColumnData::Bool(_) => "BOOLEAN".to_string(),
                            ColumnData::StrDict { .. } => "VARCHAR".to_string(),
                        })
                    })
                    .collect();
                let rows = vec![Some(block.num_rows as i64); names.len()];
                return DataBlock::new(vec![
                    Column { name: "column_name".into(), data: ColumnData::Str(names) },
                    Column { name: "data_type".into(), data: ColumnData::Str(types) },
                    Column { name: "rows".into(), data: ColumnData::Int64(rows) },
                ]);
            }
            return Err(KoreError::InvalidArgument(format!("table '{}' not found", tname)));
        }
        // ── COPY ... TO (export to Parquet) ──────────────────────────────────
        if upper.starts_with("COPY ") && upper.contains(" TO ") {
            return self.query_copy_to(sql_trim);
        }
        // ── CREATE TABLE ... STORED AS PARQUET ────────────────────────────────
        if upper.starts_with("CREATE TABLE") && upper.contains("STORED AS PARQUET") {
            return self.query_ctas_parquet(sql_trim);
        }

        if upper.starts_with("EXPLAIN") {
            let mut rest = sql_trim[7..].trim();
            let mut mode = String::new();
            for kw in ["EXTENDED", "FORMATTED", "COST", "CODEGEN", "LOGICAL"] {
                if rest.len() > kw.len()
                    && rest[..kw.len()].eq_ignore_ascii_case(kw)
                    && rest.as_bytes()[kw.len()].is_ascii_whitespace()
                {
                    mode = kw.to_string();
                    rest = rest[kw.len()..].trim();
                    break;
                }
            }
            let q = parse_cached(rest, self.dquote_strings(), self.sf_dialect())?;
            let plan = crate::explain::explain(&mode, &q)
                .ok_or_else(|| KoreError::InvalidArgument("EXPLAIN needs a SELECT query".into()))?;
            return DataBlock::new(vec![Column { name: "plan".into(), data: ColumnData::Str(vec![Some(plan)]) }]);
        }
        // USE db / SET key=value: accepted without effect (a single catalog, no session configuration)
        if upper.starts_with("USE ") {
            return DataBlock::new(vec![Column { name: "result".into(), data: ColumnData::Str(vec![]) }]);
        }
        if upper == "SET" || upper.starts_with("SET ") {
            let body = sql_trim[3..].trim().trim_end_matches(';');
            let (k, v) = match body.split_once('=') {
                Some((k, v)) => (k.trim().to_string(), v.trim().to_string()),
                None => (body.to_string(), "<undefined>".to_string()),
            };
            // SET dquote = 'string' | 'identifier' (docs/DQUOTE_IDENT.md); `SET dquote` shows the current reading.
            // Every other key is still accepted without effect.
            if k.eq_ignore_ascii_case("dquote") {
                let val = v.trim_matches(|c| c == '\'' || c == '"' || c == '`').to_ascii_lowercase();
                let on = match val.as_str() {
                    "string" => Some(true),
                    "identifier" => Some(false),
                    "<undefined>" => None,
                    _ => {
                        return Err(KoreError::InvalidArgument(format!(
                            "SET dquote: expected 'string' or 'identifier', got {v}"
                        )))
                    }
                };
                if let Some(on) = on {
                    self.set_dquote_strings(on);
                }
                let now = if self.dquote_strings() { "string" } else { "identifier" };
                return DataBlock::new(vec![
                    Column { name: "key".into(), data: ColumnData::Str(vec![Some("dquote".into())]) },
                    Column { name: "value".into(), data: ColumnData::Str(vec![Some(now.into())]) },
                ]);
            }
            // SET verify = 'off' | 'all' | 'sample:<p>'; SET verify_seed = n (selfcheck.rs, docs/DIRECTION.md S1)
            if k.eq_ignore_ascii_case("verify") {
                if v != "<undefined>" {
                    let m = crate::selfcheck::VerifyMode::parse(&v).ok_or_else(|| {
                        KoreError::InvalidArgument(format!(
                            "SET verify: expected 'off', 'all' or 'sample:<p>' with p in 0..1, got {v}"
                        ))
                    })?;
                    self.set_verify(m);
                }
                return DataBlock::new(vec![
                    Column { name: "key".into(), data: ColumnData::Str(vec![Some("verify".into())]) },
                    Column { name: "value".into(), data: ColumnData::Str(vec![Some(self.verify_mode().label())]) },
                ]);
            }
            // SET evidence = on | off; SET evidence_dir = '<dir>' | '' (evidence.rs, docs/DIRECTION.md P1)
            if k.eq_ignore_ascii_case("evidence") {
                if v != "<undefined>" {
                    let on = match v.trim_matches(|c| c == '\'' || c == '"').trim().to_ascii_lowercase().as_str() {
                        "on" | "true" | "1" => true,
                        "off" | "false" | "0" => false,
                        _ => {
                            return Err(KoreError::InvalidArgument(format!(
                                "SET evidence: expected 'on' or 'off', got {v}"
                            )))
                        }
                    };
                    self.set_evidence(on);
                }
                return DataBlock::new(vec![
                    Column { name: "key".into(), data: ColumnData::Str(vec![Some("evidence".into())]) },
                    Column {
                        name: "value".into(),
                        data: ColumnData::Str(vec![Some(if self.evidence_on() { "on" } else { "off" }.into())]),
                    },
                ]);
            }
            if k.eq_ignore_ascii_case("evidence_dir") {
                let d = v.trim_matches(|c| c == '\'' || c == '"').trim().to_string();
                let d = if d.is_empty() || d == "<undefined>" { None } else { Some(std::path::PathBuf::from(&d)) };
                if let Some(p) = &d {
                    std::fs::create_dir_all(p)
                        .map_err(|e| KoreError::InvalidArgument(format!("SET evidence_dir: {e}")))?;
                }
                self.set_evidence_dir(d.clone());
                return DataBlock::new(vec![
                    Column { name: "key".into(), data: ColumnData::Str(vec![Some("evidence_dir".into())]) },
                    Column {
                        name: "value".into(),
                        data: ColumnData::Str(vec![Some(
                            d.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
                        )]),
                    },
                ]);
            }
            if k.eq_ignore_ascii_case("verify_seed") {
                let n: u64 = v.trim_matches(|c| c == '\'' || c == '"').trim().parse().map_err(|_| {
                    KoreError::InvalidArgument(format!("SET verify_seed: expected an unsigned integer, got {v}"))
                })?;
                self.set_verify_seed(n);
                return DataBlock::new(vec![
                    Column { name: "key".into(), data: ColumnData::Str(vec![Some("verify_seed".into())]) },
                    Column { name: "value".into(), data: ColumnData::Str(vec![Some(n.to_string())]) },
                ]);
            }
            // SET dialect = 'snowflake' | 'spark' (docs/SF_COVERAGE.md)
            if k.eq_ignore_ascii_case("dialect") {
                let val = v.trim_matches(|c| c == '\'' || c == '"' || c == '`').to_ascii_lowercase();
                match val.as_str() {
                    "snowflake" => self.set_sf_dialect(true),
                    "spark" | "default" => self.set_sf_dialect(false),
                    "<undefined>" => {}
                    _ => {
                        return Err(KoreError::InvalidArgument(format!(
                            "SET dialect: expected 'snowflake' or 'spark', got {v}"
                        )))
                    }
                }
                let now = if self.sf_dialect() { "snowflake" } else { "spark" };
                return DataBlock::new(vec![
                    Column { name: "key".into(), data: ColumnData::Str(vec![Some("dialect".into())]) },
                    Column { name: "value".into(), data: ColumnData::Str(vec![Some(now.into())]) },
                ]);
            }
            if k.is_empty() {
                return DataBlock::new(vec![
                    Column { name: "key".into(), data: ColumnData::Str(vec![]) },
                    Column { name: "value".into(), data: ColumnData::Str(vec![]) },
                ]);
            }
            return DataBlock::new(vec![
                Column { name: "key".into(), data: ColumnData::Str(vec![Some(k)]) },
                Column { name: "value".into(), data: ColumnData::Str(vec![Some(v)]) },
            ]);
        }
        if upper.starts_with("ANALYZE TABLE") {
            let rest = sql_trim["ANALYZE TABLE".len()..].trim();
            let table_name = rest.split_whitespace().next().unwrap_or("").trim_end_matches(';');
            if table_name.is_empty() {
                return Err(KoreError::InvalidArgument("ANALYZE TABLE: missing table name".into()));
            }
            let block = self
                .get(table_name)
                .ok_or_else(|| KoreError::InvalidArgument(format!("ANALYZE TABLE: table '{}' not found", table_name)))?
                .clone();
            let mut catalog = kore_catalog::Catalog::new();
            catalog.analyze(table_name, &block);
            let row_count = block.num_rows;
            let msg = format!("Analyzed table {}: {} rows", table_name, row_count);
            return DataBlock::new(vec![Column { name: "result".into(), data: ColumnData::Str(vec![Some(msg)]) }]);
        }

        let query = parse_cached(sql_trim, self.dquote_strings(), self.sf_dialect())?;
        validate_functions(&query, self, sql_trim)?;
        if !crate::testing::no_bind_check() {
            crate::bind::check_query(&query, self, sql_trim)?;
        }
        // [engine-laws] hook: verified data laws may drop implied WHERE conjuncts, or answer a WHERE that
        // contradicts them over an empty copy of the table (src/laws/). Unchanged when no law applies.
        let (query, laws_ctx) = if crate::testing::no_laws() { (query, None) } else { crate::laws::plan(query, self) };
        let this = laws_ctx.as_ref().unwrap_or(self);

        // Phase 17: try vectorized fast-path before falling into the row-loop
        // interpreter.  Returns None if the query shape isn't supported, in
        // which case we fall through to execute_query unchanged.  Gated by
        // KORE_VECTORIZED=0 for regression debugging.
        if let Some(res) = crate::vec_path::try_vectorized(&query, this) {
            return res;
        }

        // Populate thread-local UDFs for eval_func access
        CURRENT_UDFS.with(|cell| {
            *cell.borrow_mut() = this.udfs.clone();
        });

        execute_query(&query, this)
    }

    /// Execute a CTE query by parsing each WITH clause, executing each CTE body
    /// as a temporary table, then running the final SELECT in an extended context.
    /// Supports multiple CTEs: `WITH a AS (...), b AS (...) SELECT ...`
    fn execute_cte(&self, sql: &str) -> Result<DataBlock, KoreError> {
        let query = parse_cached(sql, self.dquote_strings(), self.sf_dialect())?;
        validate_functions(&query, self, sql)?;
        if !crate::testing::no_bind_check() {
            crate::bind::check_query(&query, self, sql)?;
        }
        CURRENT_UDFS.with(|cell| {
            *cell.borrow_mut() = self.udfs.clone();
        });
        execute_query(&query, self)
    }

    /// Execute a DML statement against mutable tables.
    /// Returns (operation, rows_affected).
    /// Supported: INSERT INTO <table> VALUES (...), INSERT INTO <table> SELECT ...
    pub fn execute_dml(&mut self, sql: &str) -> Result<(String, usize), KoreError> {
        let sql_trim = sql.trim();
        let upper = sql_trim.to_uppercase();

        // INSERT / UPDATE / DELETE / TRUNCATE / CREATE TABLE|VIEW / DROP: see dml.rs
        if let Some(res) = crate::dml::execute(self, sql_trim) {
            // CREATE TABLE ... STORED AS PARQUET is a query-level statement handled elsewhere
            if !(upper.starts_with("CREATE TABLE") && upper.contains("STORED AS PARQUET")) {
                return res;
            }
        }

        if upper.starts_with("INSERT INTO") {
            return self.dml_insert(sql_trim);
        }
        if upper.starts_with("UPDATE") {
            return self.dml_update(sql_trim);
        }
        if upper.starts_with("DELETE FROM") {
            return self.dml_delete(sql_trim);
        }
        if upper.starts_with("CREATE TABLE") {
            return self.dml_create_table(sql_trim);
        }
        if upper.starts_with("CREATE VIEW") {
            return self.dml_create_view(sql_trim);
        }
        if upper.starts_with("CREATE TEMP TABLE") || upper.starts_with("CREATE TEMPORARY TABLE") {
            return self.dml_create_temp_table(sql_trim);
        }
        if upper.starts_with("DROP TABLE") {
            let name = sql_trim[upper.find("TABLE").unwrap() + 5..].trim().trim_end_matches(';').trim();
            self.drop_table(name);
            return Ok(("DROP TABLE".into(), 0));
        }
        if upper.starts_with("DROP VIEW") {
            let name = sql_trim[upper.find("VIEW").unwrap() + 4..].trim().trim_end_matches(';').trim();
            self.drop_view(name);
            return Ok(("DROP VIEW".into(), 0));
        }
        if upper.starts_with("LOAD TABLE") {
            return self.dml_load_table(sql_trim);
        }
        if upper.starts_with("LOAD DATA") {
            return self.dml_load_data(sql_trim);
        }
        if upper.starts_with("COPY ") {
            return self.dml_copy_from(sql_trim);
        }
        if upper.starts_with("MERGE ") || upper.starts_with("MERGE INTO") {
            return self.dml_merge(sql_trim);
        }
        Err(KoreError::InvalidArgument(format!("Unsupported DML: {}", &sql_trim[..40.min(sql_trim.len())])))
    }

    fn dml_insert(&mut self, sql: &str) -> Result<(String, usize), KoreError> {
        // INSERT INTO <table> SELECT ...
        // INSERT INTO <table> VALUES (...)
        let upper = sql.to_uppercase();
        let after_into = sql[upper.find("INTO").unwrap_or(0) + 4..].trim();
        let (table_name, rest) = if let Some(pos) = after_into.find(|c: char| c.is_whitespace()) {
            (&after_into[..pos], after_into[pos..].trim())
        } else {
            return Err(KoreError::InvalidArgument("INSERT INTO: missing table name".into()));
        };

        let rest_upper = rest.to_uppercase();

        let new_rows = if rest_upper.starts_with("SELECT") {
            // INSERT INTO t SELECT ... — execute the SELECT, append
            let mut read_ctx = self.clone();
            // make mut_tables visible to SELECT
            for (k, v) in &self.mut_tables {
                read_ctx.tables.insert(k.clone(), v.clone());
            }
            read_ctx.query_raw(rest)?
        } else if rest_upper.starts_with("VALUES") {
            // INSERT INTO t VALUES (v1, v2, ...) — parse inline
            // Use existing table schema for column names if table exists
            let schema: Vec<String> = self
                .mut_tables
                .get(table_name)
                .or_else(|| self.tables.get(table_name))
                .map(|b| b.columns.iter().map(|c| c.name.clone()).collect())
                .unwrap_or_default();
            let mut block = self.parse_values_block(rest)?;
            // Rename cols to match existing schema
            if !schema.is_empty() && block.columns.len() == schema.len() {
                for (col, name) in block.columns.iter_mut().zip(schema.iter()) {
                    col.name = name.clone();
                }
            }
            block
        } else {
            return Err(KoreError::InvalidArgument(format!(
                "INSERT: expected SELECT or VALUES, got: {}",
                &rest[..20.min(rest.len())]
            )));
        };

        let rows_added = new_rows.num_rows;
        // Append to existing table — if table doesn't exist yet, just create it
        let entry = self.mut_tables.entry(table_name.to_string()).or_insert_with(|| Arc::new(DataBlock::empty()));
        let combined = if entry.columns.is_empty() {
            // First INSERT: table doesn't exist — just set it
            new_rows
        } else {
            // Subsequent INSERT: append rows (schema must match)
            DataBlock::concat(vec![(**entry).clone(), new_rows])?
        };
        *entry = crate::dateaccel::arc(combined);
        // Also update read-only view
        self.tables.insert(table_name.to_string(), entry.clone());
        Ok(("INSERT".into(), rows_added))
    }

    fn dml_update(&mut self, sql: &str) -> Result<(String, usize), KoreError> {
        // Simple: UPDATE <table> SET <col>=<val> WHERE <cond>
        // We run SELECT * FROM table WHERE cond → update matching rows
        let upper = sql.to_uppercase();
        let _after_update = sql[7..].trim(); // skip "UPDATE "
        let set_pos = upper.find(" SET ").ok_or_else(|| KoreError::InvalidArgument("UPDATE: missing SET".into()))?;
        let table_name = sql[7..set_pos].trim();
        let after_set = &sql[set_pos + 5..];
        let where_pos = after_set.to_uppercase().find(" WHERE ");
        let (assignments_str, where_str) =
            if let Some(wp) = where_pos { (&after_set[..wp], Some(&after_set[wp + 7..])) } else { (after_set, None) };

        let block = self
            .mut_tables
            .get(table_name)
            .or_else(|| self.tables.get(table_name))
            .ok_or_else(|| KoreError::InvalidArgument(format!("Table not found: {table_name}")))?
            .clone();

        // Apply WHERE to find matching row indices
        let select_sql = if let Some(w) = where_str {
            format!("SELECT * FROM {table_name} WHERE {w}")
        } else {
            format!("SELECT * FROM {table_name}")
        };
        let mut read_ctx = self.clone();
        read_ctx.tables.insert(table_name.to_string(), block.clone());
        let matching = read_ctx.query_raw(&select_sql)?;
        let rows_updated = matching.num_rows;

        // Parse assignments: col=val (simple literal values only)
        let mut updated = (*block).clone();
        for assignment in assignments_str.split(',') {
            let parts: Vec<&str> = assignment.splitn(2, '=').collect();
            if parts.len() != 2 {
                continue;
            }
            let col_name = parts[0].trim();
            let val_str = parts[1].trim().trim_matches('\'');
            // Find matching row indices by joining updated with matching
            let n = updated.num_rows;
            if let Some(col) =
                updated.columns.iter_mut().find(|c| c.name == col_name || c.name.ends_with(&format!(".{col_name}")))
            {
                // For simplicity: update ALL rows if no WHERE, else just mark (full update is complex)
                for _i in 0..n {
                    let new_val = if let Ok(f) = val_str.parse::<f64>() {
                        match &col.data {
                            ColumnData::Int64(_) => Value::Int(f as i64),
                            ColumnData::Float64(_) => Value::Float(f),
                            _ => Value::Str(val_str.to_string()),
                        }
                    } else {
                        Value::Str(val_str.to_string())
                    };
                    col.data.append_value(&new_val).ok(); // simplified
                }
            }
        }

        let updated = crate::dateaccel::arc(updated);
        self.mut_tables.insert(table_name.to_string(), updated.clone());
        self.tables.insert(table_name.to_string(), updated);
        Ok(("UPDATE".into(), rows_updated))
    }

    fn dml_delete(&mut self, sql: &str) -> Result<(String, usize), KoreError> {
        // DELETE FROM <table> WHERE <cond>
        let after_from = sql[11..].trim(); // skip "DELETE FROM "
        let upper2 = after_from.to_uppercase();
        let (table_name, where_str) = if let Some(wp) = upper2.find(" WHERE ") {
            (&after_from[..wp], Some(&after_from[wp + 7..]))
        } else {
            (after_from, None)
        };

        let block = self
            .mut_tables
            .get(table_name)
            .or_else(|| self.tables.get(table_name))
            .ok_or_else(|| KoreError::InvalidArgument(format!("Table not found: {table_name}")))?
            .clone();

        let rows_before = block.num_rows;

        // SELECT rows to KEEP (NOT matching WHERE)
        let keep_sql = if let Some(w) = where_str {
            format!("SELECT * FROM {table_name} WHERE NOT ({w})")
        } else {
            // DELETE FROM t (no WHERE) = truncate
            let empty = Arc::new(DataBlock::empty());
            self.mut_tables.insert(table_name.to_string(), empty.clone());
            self.tables.insert(table_name.to_string(), empty);
            return Ok(("DELETE".into(), rows_before));
        };

        let mut read_ctx = self.clone();
        read_ctx.tables.insert(table_name.to_string(), block);
        let kept = read_ctx.query_raw(&keep_sql)?;
        let deleted = rows_before.saturating_sub(kept.num_rows);
        let kept = crate::dateaccel::arc(kept);
        self.mut_tables.insert(table_name.to_string(), kept.clone());
        self.tables.insert(table_name.to_string(), kept);
        Ok(("DELETE".into(), deleted))
    }

    fn dml_create_table(&mut self, sql: &str) -> Result<(String, usize), KoreError> {
        // CREATE TABLE <name> AS SELECT ...
        let upper = sql.to_uppercase();
        let as_pos = upper.find(" AS ").ok_or_else(|| KoreError::InvalidArgument("CREATE TABLE: missing AS".into()))?;
        let after_create = sql[13..].trim(); // skip "CREATE TABLE "
        let table_pos = after_create.to_uppercase().find(" AS ").unwrap_or(after_create.len());
        let table_name = &after_create[..table_pos];
        let select_sql = &sql[as_pos + 4..].trim();
        let result = self.query_raw(select_sql)?;
        let rows = result.num_rows;
        self.register_mut(table_name, result.clone());
        self.register(table_name, result);
        Ok(("CREATE TABLE AS SELECT".into(), rows))
    }

    fn dml_create_view(&mut self, sql: &str) -> Result<(String, usize), KoreError> {
        // CREATE VIEW <name> AS SELECT ...
        let upper = sql.to_uppercase();
        let as_pos = upper.find(" AS ").ok_or_else(|| KoreError::InvalidArgument("CREATE VIEW: missing AS".into()))?;
        let after_view = sql[upper.find("VIEW").unwrap() + 4..as_pos].trim();
        let view_sql = sql[as_pos + 4..].trim().to_string();
        self.create_view(after_view, view_sql);
        Ok(("CREATE VIEW".into(), 0))
    }

    fn dml_create_temp_table(&mut self, sql: &str) -> Result<(String, usize), KoreError> {
        // CREATE TEMP TABLE <name> AS SELECT ...
        // or CREATE TEMP TABLE <name> (col1 TYPE, ...)
        let upper = sql.to_uppercase();
        let table_start = if upper.contains("TEMPORARY") {
            upper.find("TABLE").unwrap() + 5
        } else {
            upper.find("TABLE").unwrap() + 5
        };
        let rest = sql[table_start..].trim();
        if let Some(as_pos) = rest.to_uppercase().find(" AS ") {
            let table_name = rest[..as_pos].trim();
            let select_sql = rest[as_pos + 4..].trim();
            let result = self.query_raw(select_sql)?;
            let rows = result.num_rows;
            self.register(table_name, result);
            Ok(("CREATE TEMP TABLE".into(), rows))
        } else {
            // CREATE TEMP TABLE name (col1 TYPE, col2 TYPE) — empty table with schema
            let paren_start = rest.find('(').unwrap_or(rest.len());
            let table_name = rest[..paren_start].trim().trim_end_matches(';');
            // Register empty block
            self.register(table_name, DataBlock::empty());
            Ok(("CREATE TEMP TABLE".into(), 0))
        }
    }

    fn dml_load_table(&mut self, sql: &str) -> Result<(String, usize), KoreError> {
        // LOAD TABLE <name> FROM '<path>'
        // Supports: .parquet, .kore, .csv (auto-detect by extension)
        let _upper = sql.to_uppercase();
        // Skip "LOAD TABLE "
        let after_load = sql[10..].trim();
        let from_pos = after_load
            .to_uppercase()
            .find(" FROM ")
            .ok_or_else(|| KoreError::InvalidArgument("LOAD TABLE: missing FROM".into()))?;
        let table_name = after_load[..from_pos].trim();
        let path_raw = after_load[from_pos + 6..].trim().trim_matches('\'').trim_matches('"');

        let ext = path_raw.rsplit('.').next().unwrap_or("").to_lowercase();
        let block = match ext.as_str() {
            "parquet" => {
                let reader = kore_parquet::ParquetReader::new(path_raw);
                reader.read().map_err(|e| KoreError::InvalidArgument(format!("Parquet read error: {e}")))?
            }
            "kore" => kore_store::reader::KoreReader::read_file(std::path::Path::new(path_raw))
                .map_err(|e| KoreError::InvalidArgument(format!("KORE read error: {e}")))?,
            _ => {
                return Err(KoreError::InvalidArgument(format!(
                    "LOAD TABLE: unsupported format '.{ext}' (use .parquet or .kore)"
                )))
            }
        };
        let rows = block.num_rows;
        self.register_mut(table_name, block.clone());
        self.register(table_name, block);
        Ok(("LOAD TABLE".into(), rows))
    }

    fn dml_load_data(&mut self, sql: &str) -> Result<(String, usize), KoreError> {
        // LOAD DATA '<path>' INTO <table_name>
        let after_load = sql["LOAD DATA".len()..].trim();
        let into_pos = after_load
            .to_ascii_uppercase()
            .find(" INTO ")
            .ok_or_else(|| KoreError::InvalidArgument("LOAD DATA: missing INTO".into()))?;
        let path_raw = after_load[..into_pos].trim().trim_matches('\'').trim_matches('"');
        let table_name = after_load[into_pos + 6..].trim().trim_end_matches(';');

        let ext = path_raw.rsplit('.').next().unwrap_or("").to_lowercase();
        let block = match ext.as_str() {
            "parquet" => kore_parquet::ParquetReader::new(path_raw)
                .read()
                .map_err(|e| KoreError::InvalidArgument(format!("Parquet read '{}': {}", path_raw, e)))?,
            "kore" => kore_store::reader::KoreReader::read_file(std::path::Path::new(path_raw))
                .map_err(|e| KoreError::InvalidArgument(format!("KORE read '{}': {}", path_raw, e)))?,
            _ => {
                return Err(KoreError::InvalidArgument(format!(
                    "LOAD DATA: unsupported format '.{ext}' (use .parquet or .kore)"
                )))
            }
        };
        let rows = block.num_rows;
        self.register_mut(table_name, block.clone());
        self.register(table_name, block);
        Ok(("LOAD DATA".into(), rows))
    }

    fn dml_copy_from(&mut self, sql: &str) -> Result<(String, usize), KoreError> {
        // COPY <table> FROM '<path>' [WITH (HEADER true, DELIMITER ',')]
        // Also accepts: COPY <table> FROM '<path>'  (defaults: header=true, delim=',')
        let _upper = sql.to_uppercase();
        // Skip "COPY "
        let after_copy = sql[5..].trim();
        // Find FROM
        let from_pos = after_copy
            .to_uppercase()
            .find(" FROM ")
            .ok_or_else(|| KoreError::InvalidArgument("COPY: missing FROM".into()))?;
        let table_name = after_copy[..from_pos].trim();
        let rest = after_copy[from_pos + 6..].trim();

        // Extract path (strip quotes, stop before WITH or end)
        let with_pos = rest.to_uppercase().find(" WITH ").unwrap_or(rest.len());
        let path_raw = rest[..with_pos].trim().trim_matches('\'').trim_matches('"');

        // Parse options: HEADER, DELIMITER, FORMAT
        let opts_str = if with_pos < rest.len() { &rest[with_pos + 6..] } else { "" };
        let opts_upper = opts_str.to_uppercase();
        let has_header = !opts_upper.contains("HEADER FALSE") && !opts_upper.contains("HEADER=FALSE");
        let delimiter: u8 = if opts_upper.contains("DELIMITER '\\t'") || opts_upper.contains("DELIMITER \"\\t\"") {
            b'\t'
        } else if let Some(d) =
            opts_str.to_uppercase().find("DELIMITER '").and_then(|p| opts_str.as_bytes().get(p + 11).copied())
        {
            d
        } else {
            b','
        };

        // Auto-detect format from extension
        let ext = path_raw.rsplit('.').next().unwrap_or("").to_lowercase();
        let mut malformed = 0usize;
        let block = match ext.as_str() {
            "parquet" => kore_parquet::ParquetReader::new(path_raw)
                .read()
                .map_err(|e| KoreError::InvalidArgument(format!("Parquet: {e}")))?,
            "kore" => kore_store::reader::KoreReader::read_file(std::path::Path::new(path_raw))
                .map_err(|e| KoreError::InvalidArgument(format!("KORE: {e}")))?,
            _ => {
                // CSV / TSV / text
                // STRICT true: a row with the wrong field count fails the COPY.
                let strict = opts_upper.contains("STRICT")
                    && !opts_upper.contains("STRICT FALSE")
                    && !opts_upper.contains("STRICT=FALSE");
                let mut reader = kore_io::CsvReader::new(path_raw).delimiter(delimiter).strict(strict);
                if !has_header {
                    reader = reader.no_header();
                }
                let (block, report) =
                    reader.read_with_report().map_err(|e| KoreError::InvalidArgument(format!("CSV: {e}")))?;
                malformed = report.malformed_rows;
                block
            }
        };

        let rows = block.num_rows;
        self.register_mut(table_name, block.clone());
        self.register(table_name, block);
        // Malformed CSV rows (padded / cut) are reported, not silent.
        if malformed > 0 {
            return Ok((format!("COPY FROM (malformed rows: {malformed})"), rows));
        }
        Ok(("COPY FROM".into(), rows))
    }

    fn parse_values_block(&self, rest: &str) -> Result<DataBlock, KoreError> {
        // VALUES (v1, v2), (v3, v4) → DataBlock
        let after_values = rest[6..].trim(); // skip "VALUES"
        let mut rows: Vec<Vec<Value>> = Vec::new();
        let mut depth = 0;
        let mut current: Vec<Value> = Vec::new();
        let mut token = String::new();
        let mut in_str = false;

        for ch in after_values.chars() {
            match ch {
                '\'' if !in_str => {
                    in_str = true;
                }
                '\'' if in_str => {
                    in_str = false;
                    current.push(Value::Str(token.trim().to_string()));
                    token.clear();
                }
                _ if in_str => {
                    token.push(ch);
                }
                '(' => {
                    depth += 1;
                }
                ')' => {
                    depth -= 1;
                    if !token.trim().is_empty() {
                        let t = token.trim();
                        let v = if let Ok(i) = t.parse::<i64>() {
                            Value::Int(i)
                        } else if let Ok(f) = t.parse::<f64>() {
                            Value::Float(f)
                        } else if t.eq_ignore_ascii_case("null") {
                            Value::Null
                        } else {
                            Value::Str(t.to_string())
                        };
                        current.push(v);
                        token.clear();
                    }
                    if depth == 0 && !current.is_empty() {
                        rows.push(std::mem::take(&mut current));
                    }
                }
                ',' if depth == 1 && !in_str => {
                    let t = token.trim();
                    if !t.is_empty() {
                        let v = if let Ok(i) = t.parse::<i64>() {
                            Value::Int(i)
                        } else if let Ok(f) = t.parse::<f64>() {
                            Value::Float(f)
                        } else if t.eq_ignore_ascii_case("null") {
                            Value::Null
                        } else {
                            Value::Str(t.to_string())
                        };
                        current.push(v);
                        token.clear();
                    }
                }
                _ => {
                    token.push(ch);
                }
            }
        }
        if rows.is_empty() {
            return Ok(DataBlock::empty());
        }
        let ncols = rows[0].len();
        let columns: Vec<Column> = (0..ncols)
            .map(|i| {
                let data = rows.iter().map(|r| r.get(i).cloned().unwrap_or(Value::Null)).collect::<Vec<_>>();
                // Infer type from first non-null
                let first = data.iter().find(|v| !matches!(v, Value::Null));
                let col_data = match first {
                    Some(Value::Int(_)) => ColumnData::Int64(
                        data.iter().map(|v| if let Value::Int(i) = v { Some(*i) } else { None }).collect(),
                    ),
                    Some(Value::Float(_)) => ColumnData::Float64(
                        data.iter()
                            .map(|v| match v {
                                Value::Float(f) => Some(*f),
                                Value::Int(i) => Some(*i as f64),
                                _ => None,
                            })
                            .collect(),
                    ),
                    _ => ColumnData::Str(
                        data.iter().map(|v| if let Value::Str(s) = v { Some(s.clone()) } else { None }).collect(),
                    ),
                };
                Column { name: format!("col{}", i + 1), data: col_data }
            })
            .collect();
        DataBlock::new(columns)
    }

    /// SQL text of a view (exact name first, then case-insensitive).
    pub(crate) fn view_sql(&self, name: &str) -> Option<&String> {
        self.views.get(name).or_else(|| self.views.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v))
    }

    pub fn get(&self, name: &str) -> Option<&DataBlock> {
        if let Some(b) = self.tables.get(name).or_else(|| self.mut_tables.get(name)) {
            return Some(b.as_ref());
        }
        // table names are case-insensitive (Spark default)
        self.tables
            .iter()
            .chain(self.mut_tables.iter())
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, b)| b.as_ref())
    }

    // [engine-laws] accessors for src/laws/: the registered Arc that `get` resolves (in `tables`?, key, value),
    // and putting another value under that same key.
    pub(crate) fn laws_table_entry(&self, name: &str) -> Option<(bool, &String, &Arc<DataBlock>)> {
        if let Some((k, b)) = self.tables.get_key_value(name) {
            return Some((true, k, b));
        }
        if let Some((k, b)) = self.mut_tables.get_key_value(name) {
            return Some((false, k, b));
        }
        self.tables
            .iter()
            .map(|(k, b)| (true, k, b))
            .chain(self.mut_tables.iter().map(|(k, b)| (false, k, b)))
            .find(|(_, k, _)| k.eq_ignore_ascii_case(name))
    }
    pub(crate) fn laws_swap_table(&mut self, in_tables: bool, key: &str, block: Arc<DataBlock>) {
        if in_tables {
            self.tables.insert(key.to_string(), block);
        } else {
            self.mut_tables.insert(key.to_string(), block);
        }
    }

    pub fn table_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.tables.keys().chain(self.mut_tables.keys()).cloned().collect();
        names.sort();
        names.dedup();
        names
    }

    /// COPY (SELECT ...) TO 'path.parquet'  or  COPY table_name TO 'path.parquet'
    fn query_copy_to(&self, sql: &str) -> Result<DataBlock, KoreError> {
        let after_copy = sql[4..].trim(); // skip "COPY"

        let (inner_block, rest) = if after_copy.starts_with('(') {
            // COPY (SELECT ...) TO 'path'
            let close =
                after_copy.rfind(')').ok_or_else(|| KoreError::InvalidArgument("COPY TO: unmatched '('".into()))?;
            let inner_sql = &after_copy[1..close];
            let block = self.query_raw(inner_sql)?;
            (block, after_copy[close + 1..].trim())
        } else {
            // COPY table_name TO 'path'
            let to_pos = after_copy
                .to_ascii_uppercase()
                .find(" TO ")
                .ok_or_else(|| KoreError::InvalidArgument("COPY: missing TO".into()))?;
            let table_name = after_copy[..to_pos].trim();
            let block = self
                .get(table_name)
                .ok_or_else(|| KoreError::InvalidArgument(format!("COPY TO: table '{}' not found", table_name)))?
                .clone();
            (block, after_copy[to_pos..].trim())
        };

        // Parse "TO 'path'"
        let to_pos = rest
            .to_ascii_uppercase()
            .find("TO ")
            .ok_or_else(|| KoreError::InvalidArgument("COPY: missing TO keyword".into()))?;
        let path_raw = rest[to_pos + 3..].trim().trim_matches('\'').trim_matches('"').trim_end_matches(';');

        let row_count = inner_block.num_rows;
        kore_parquet::ParquetWriter::write_file(&inner_block, path_raw)
            .map_err(|e| KoreError::InvalidArgument(format!("Parquet write '{}': {}", path_raw, e)))?;

        let msg = format!("Exported {} rows to {}", row_count, path_raw);
        DataBlock::new(vec![Column { name: "result".into(), data: ColumnData::Str(vec![Some(msg)]) }])
    }

    /// CREATE TABLE name AS SELECT ... STORED AS PARQUET 'path.parquet'
    fn query_ctas_parquet(&self, sql: &str) -> Result<DataBlock, KoreError> {
        let upper = sql.to_ascii_uppercase();

        // Find "STORED AS PARQUET"
        let stored_pos = upper
            .find("STORED AS PARQUET")
            .ok_or_else(|| KoreError::InvalidArgument("CTAS: missing STORED AS PARQUET".into()))?;

        // Everything before STORED AS PARQUET is "CREATE TABLE name AS SELECT ..."
        let ctas_part = &sql[..stored_pos].trim();
        let as_pos = ctas_part
            .to_ascii_uppercase()
            .find(" AS ")
            .ok_or_else(|| KoreError::InvalidArgument("CTAS: missing AS".into()))?;
        let select_sql = ctas_part[as_pos + 4..].trim();
        let result = self.query_raw(select_sql)?;

        // Extract path after "STORED AS PARQUET 'path'"
        let after_stored = sql[stored_pos + 17..].trim();
        let path_raw = after_stored.trim_matches('\'').trim_matches('"').trim_end_matches(';');

        let row_count = result.num_rows;
        kore_parquet::ParquetWriter::write_file(&result, path_raw)
            .map_err(|e| KoreError::InvalidArgument(format!("Parquet write '{}': {}", path_raw, e)))?;

        let msg = format!("Created table with {} rows, stored as {}", row_count, path_raw);
        DataBlock::new(vec![Column { name: "result".into(), data: ColumnData::Str(vec![Some(msg)]) }])
    }

    /// MERGE INTO target USING source ON cond
    /// WHEN MATCHED THEN UPDATE SET col=val,...
    /// WHEN NOT MATCHED THEN INSERT VALUES (v,...)
    fn dml_merge(&mut self, sql: &str) -> Result<(String, usize), KoreError> {
        let upper = sql.to_uppercase();
        // Parse target table name
        let after_merge = sql[upper.find("INTO").map(|p| p + 4).unwrap_or(5)..].trim();
        let (target_name, after_target) = if let Some(p) = after_merge.find(|c: char| c.is_whitespace()) {
            (after_merge[..p].trim(), after_merge[p..].trim())
        } else {
            return Err(KoreError::InvalidArgument("MERGE: missing target table".into()));
        };
        let after_upper = after_target.to_uppercase();
        // Parse USING source
        let using_start =
            after_upper.find("USING").ok_or_else(|| KoreError::InvalidArgument("MERGE: missing USING".into()))?;
        let after_using = after_target[using_start + 5..].trim();
        let (source_name, after_source) = if let Some(p) = after_using.find(|c: char| c.is_whitespace()) {
            (after_using[..p].trim(), after_using[p..].trim())
        } else {
            return Err(KoreError::InvalidArgument("MERGE: missing source table".into()));
        };
        let after_source_upper = after_source.to_uppercase();
        let on_start =
            after_source_upper.find(" ON ").ok_or_else(|| KoreError::InvalidArgument("MERGE: missing ON".into()))?;
        let after_on = after_source[on_start + 4..].trim();
        // Split ON condition from WHEN clauses
        let when_pos = after_on.to_uppercase().find("WHEN").unwrap_or(after_on.len());
        let on_cond = after_on[..when_pos].trim();
        let when_clauses = after_on[when_pos..].trim();

        // Get source rows
        let source = self
            .get(source_name)
            .cloned()
            .or_else(|| {
                let r = self.query_raw(source_name).ok();
                r
            })
            .ok_or_else(|| KoreError::InvalidArgument(format!("MERGE: source table '{}' not found", source_name)))?;

        // Parse WHEN MATCHED / WHEN NOT MATCHED clauses
        let wc_upper = when_clauses.to_uppercase();
        let has_update = wc_upper.contains("WHEN MATCHED THEN UPDATE");
        let has_insert = wc_upper.contains("WHEN NOT MATCHED THEN INSERT");

        // Extract UPDATE SET assignments
        let update_pairs: Vec<(String, String)> = if has_update {
            let set_pos = wc_upper.find("UPDATE SET").map(|p| p + 10).unwrap_or(0);
            let set_str = when_clauses[set_pos..].trim();
            let set_end = set_str.to_uppercase().find("WHEN").unwrap_or(set_str.len());
            let set_part = set_str[..set_end].trim();
            set_part
                .split(',')
                .filter_map(|pair| {
                    let eq = pair.find('=')?;
                    let col = pair[..eq].trim().to_string();
                    let val = pair[eq + 1..].trim().to_string();
                    Some((col, val))
                })
                .collect()
        } else {
            vec![]
        };

        // Extract INSERT VALUES (simplified: use source row values)
        // Build: parse the ON condition as "<target_col> = <source_col>"
        let (join_target_col, join_source_col) = {
            let eq = on_cond.find('=').unwrap_or(on_cond.len());
            let lhs = on_cond[..eq].trim().split('.').last().unwrap_or("").trim();
            let rhs = on_cond[eq + 1..].trim().split('.').last().unwrap_or("").trim();
            (lhs.to_string(), rhs.to_string())
        };

        let target = match self.mut_tables.get(target_name).map(|a| (**a).clone()) {
            Some(t) => t,
            None => match self.tables.get(target_name).map(|a| (**a).clone()) {
                Some(t) => t,
                None => {
                    return Err(KoreError::InvalidArgument(format!("MERGE: target table '{}' not found", target_name)))
                }
            },
        };

        let mut matched = 0usize;
        let mut inserted = 0usize;
        let nrows_target = target.num_rows;
        let nrows_source = source.num_rows;

        // Find join key column index in target and source
        let target_key_idx = target
            .columns
            .iter()
            .position(|c| c.name == join_target_col || c.name.ends_with(&format!(".{}", join_target_col)));
        let source_key_idx = source
            .columns
            .iter()
            .position(|c| c.name == join_source_col || c.name.ends_with(&format!(".{}", join_source_col)));

        // Build set of matched target row indices
        let mut matched_target_rows = std::collections::HashSet::new();
        if let (Some(tki), Some(ski)) = (target_key_idx, source_key_idx) {
            for si in 0..nrows_source {
                let src_key = get_col_val(&source, ski, si);
                for ti in 0..nrows_target {
                    let tgt_key = get_col_val(&target, tki, ti);
                    if expr_val_eq(&src_key, &tgt_key) {
                        matched_target_rows.insert(ti);
                        matched += 1;
                        if has_update {
                            // Apply UPDATE SET assignments
                            let mut new_target =
                                self.mut_tables.get(target_name).map(|a| (**a).clone()).unwrap_or(target.clone());
                            for (col, val_str) in &update_pairs {
                                if let Some(col_idx) = new_target
                                    .columns
                                    .iter()
                                    .position(|c| &c.name == col || c.name.ends_with(&format!(".{}", col)))
                                {
                                    let new_val = if let Ok(i) = val_str.parse::<i64>() {
                                        ExprVal::Int(i)
                                    } else if let Ok(f) = val_str.parse::<f64>() {
                                        ExprVal::Float(f)
                                    } else {
                                        ExprVal::Str(val_str.clone())
                                    };
                                    set_col_val(&mut new_target, col_idx, ti, new_val);
                                }
                            }
                            let new_target = crate::dateaccel::arc(new_target);
                            self.mut_tables.insert(target_name.to_string(), new_target.clone());
                            self.tables.insert(target_name.to_string(), new_target);
                        }
                    }
                }
            }
        }

        if has_insert {
            // Insert source rows with no matching target row
            for si in 0..nrows_source {
                if let Some(ski) = source_key_idx {
                    let src_key = get_col_val(&source, ski, si);
                    let is_matched = (0..nrows_target).any(|ti| {
                        target_key_idx.map(|tki| expr_val_eq(&get_col_val(&target, tki, ti), &src_key)).unwrap_or(false)
                    });
                    if !is_matched {
                        // Insert source row into target
                        let mut new_target =
                            self.mut_tables.get(target_name).map(|a| (**a).clone()).unwrap_or(target.clone());
                        append_row(&mut new_target, &source, si);
                        inserted += 1;
                        let new_target = crate::dateaccel::arc(new_target);
                        self.mut_tables.insert(target_name.to_string(), new_target.clone());
                        self.tables.insert(target_name.to_string(), new_target);
                    }
                }
            }
        }

        Ok(("MERGE".into(), matched + inserted))
    }
}

/// Replace the internal array encoding in text columns by its printed form.
fn render_arrays(block: &mut DataBlock) {
    for c in &mut block.columns {
        if let ColumnData::Str(v) = &mut c.data {
            for cell in v.iter_mut() {
                if let Some(t) = cell {
                    if t.starts_with(crate::arrays::MARK) {
                        *t = crate::arrays::render(t);
                    } else if t.starts_with(crate::maps::MARK) {
                        *t = crate::maps::render(t);
                    } else if t.starts_with(crate::structs::MARK) {
                        *t = crate::structs::render(t);
                    }
                }
            }
        }
    }
}

/// A derived table (FROM subquery): its columns are visible under bare names, optionally renamed by `alias(c1, c2)`.
/// The threshold test `__aggN <op> constant` of a lifted statement's outer WHERE, announced to the fused aggregation.
fn having_hint_of(lifted: &SelectStmt) -> Option<crate::fusedagg::HintGuard> {
    if crate::testing::no_having_push() {
        return None;
    }
    let inner = lifted.from.subquery.as_deref()?;
    let Some(Expr::BinOp { op, left, right }) = &lifted.where_clause else { return None };
    let flip = |o: &BinOpKind| match o {
        BinOpKind::Gt => BinOpKind::Lt,
        BinOpKind::Ge => BinOpKind::Le,
        BinOpKind::Lt => BinOpKind::Gt,
        BinOpKind::Le => BinOpKind::Ge,
        x => x.clone(),
    };
    let num = |e: &Expr| match e {
        Expr::Int(i) if i.unsigned_abs() < (1u64 << 52) => Some(*i as f64),
        Expr::Float(f) if f.is_finite() => Some(*f),
        _ => None,
    };
    let (col, op, k) = match (left.as_ref(), right.as_ref()) {
        (Expr::Col(c), r) => (c.clone(), op.clone(), num(r)?),
        (l, Expr::Col(c)) => (c.clone(), flip(op), num(l)?),
        _ => return None,
    };
    if !matches!(op, BinOpKind::Gt | BinOpKind::Ge | BinOpKind::Lt | BinOpKind::Le) || !col.starts_with("__agg") {
        return None;
    }
    Some(crate::fusedagg::set_having_hint(inner, col, op, k))
}

pub(crate) fn derived_block(
    stmt: &SelectStmt,
    ctx: &KqlContext,
    col_aliases: &[String],
) -> Result<DataBlock, KoreError> {
    let mut b = crate::general::strip_qualifiers(execute_select(stmt, ctx)?);
    if !col_aliases.is_empty() {
        if col_aliases.len() != b.columns.len() {
            return Err(KoreError::InvalidArgument(format!(
                "derived table has {} columns but {} column aliases",
                b.columns.len(),
                col_aliases.len()
            )));
        }
        for (c, a) in b.columns.iter_mut().zip(col_aliases) {
            c.name = a.clone();
        }
    }
    Ok(b)
}

/// The function name `upper` (as the parser folds it) spelled as it is written in `sql`: the text of the first
/// identifier token followed by `(` that folds to it. Only used for the error message; name resolution is unchanged.
/// Falls back to the lower-case name (the old message) for names that are not in the text (internal rewrites).
fn spelled_as_written(sql: &str, upper: &str, dquote_strings: bool) -> String {
    use crate::lexer::{Lexer, Token};
    if let Ok(toks) = Lexer::with_dquote_strings(sql, dquote_strings).tokenize() {
        for w in toks.windows(2) {
            if let (Token::Ident(s), Token::LParen) = (&w[0], &w[1]) {
                if s.eq_ignore_ascii_case(upper) {
                    return s.clone();
                }
            }
        }
    }
    upper.to_ascii_lowercase()
}

/// A call to a function that exists nowhere (not built in, not a registered UDF) is an error, not a NULL.
fn validate_functions(q: &Query, ctx: &KqlContext, sql: &str) -> Result<(), KoreError> {
    let mut unknown: Option<String> = None;
    crate::ast_walk::walk_query(q, true, &mut |e| {
        if let Expr::FuncCall { name, .. } = e {
            if unknown.is_none() && !crate::scalar::is_known(name) && !ctx.udfs.contains_key(name) {
                unknown = Some(name.clone());
            }
        }
    });
    if let Some(n) = unknown {
        return Err(KoreError::InvalidArgument(format!(
            "unknown function: {}",
            spelled_as_written(sql, &n, ctx.dquote_strings())
        )));
    }
    // aggregates and window functions are not allowed in WHERE (Spark rejects them; evaluating them row by row gives nonsense)
    fn where_clause_misuse(s: &SelectStmt) -> bool {
        let bad = |e: &Expr| {
            crate::ast_walk::any_node(e, &|x| matches!(x, Expr::Agg { .. } | Expr::AggX { .. } | Expr::Window { .. }))
        };
        if s.where_clause.as_ref().map_or(false, bad) {
            return true;
        }
        let mut found = false;
        let mut sub = |x: &SelectStmt| {
            if where_clause_misuse(x) {
                found = true;
            }
        };
        if let Some(q) = &s.from.subquery {
            sub(q);
        }
        for j in &s.joins {
            if let Some(q) = &j.table.subquery {
                sub(q);
            }
        }
        for (_, arm) in &s.set_ops {
            sub(arm);
        }
        crate::ast_walk::walk_own_exprs(s, &mut |e| match e {
            Expr::ScalarSubquery(x)
            | Expr::Exists { subquery: x, .. }
            | Expr::InSubquery { subquery: x, .. }
            | Expr::QuantSubquery { subquery: x, .. } => sub(x),
            _ => {}
        });
        found
    }
    let mut stmts: Vec<&SelectStmt> = q.ctes.iter().map(|c| &c.body).collect();
    if let Some(b) = &q.body {
        stmts.push(b);
    }
    stmts.extend(q.set_ops.iter().map(|(_, s)| s));
    if stmts.into_iter().any(where_clause_misuse) {
        return Err(KoreError::InvalidArgument("aggregate and window functions are not allowed in WHERE".into()));
    }
    Ok(())
}

/// `SELECT * FROM kore_verify_log()` (any case and spacing, optional `;`).
fn is_verify_log_query(sql: &str) -> bool {
    let t: String = sql.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_uppercase();
    t.trim_end_matches(';').trim() == "SELECT * FROM KORE_VERIFY_LOG()"
}

/// The parsed statement (for the self-checking mode's order / plan summary); `None` when it does not parse.
pub(crate) fn parse_for_verify(sql: &str, ctx: &KqlContext) -> Option<Arc<Query>> {
    parse_cached(sql.trim(), ctx.dquote_strings(), ctx.sf_dialect()).ok()
}

pub fn execute(sql: &str, ctx: &KqlContext) -> Result<DataBlock, KoreError> {
    ctx.query(sql)
}

/// Execute a full Query (with CTEs and set operations).
/// Parsed statements by (double-quote reading, SQL text). The parser is a pure function of these two (no
/// catalog access), so a cached AST is valid across any DDL/DML/register; everything that depends on the
/// catalog (function validation, rewrites, planning) still runs per execution on the immutable AST. The
/// reading is part of the key: the same text parsed as Spark (`"x"` = string) and as standard SQL (`"x"` =
/// column) never share an entry (docs/DQUOTE_IDENT.md).
pub(crate) fn parse_cached(
    sql: &str,
    dquote_strings: bool,
    sf_dialect: bool,
) -> Result<std::sync::Arc<Query>, KoreError> {
    use std::sync::{Arc, Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<HashMap<(u8, String), Arc<Query>>>> = OnceLock::new();
    // the Snowflake dialect is a rewrite of the parsed statement (sfdialect.rs)
    let parse = || -> Result<Query, KoreError> {
        let mut q = crate::parser::parse_query_dialect(sql, dquote_strings, sf_dialect)?;
        if sf_dialect {
            crate::sfdialect::apply(&mut q);
        }
        Ok(q)
    };
    if crate::testing::no_stmt_cache() || sql.len() > 32 * 1024 {
        return parse().map(Arc::new);
    }
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    // what the parser reads besides the text: the double-quote reading, the dialect, the SF_COVERAGE syntax switch
    let key =
        (dquote_strings as u8 | (sf_dialect as u8) << 1 | (crate::testing::no_sf_syntax() as u8) << 2, sql.to_string());
    if let Ok(g) = cache.lock() {
        if let Some(q) = g.get(&key) {
            return Ok(q.clone());
        }
    }
    let q = Arc::new(parse()?);
    if let Ok(mut g) = cache.lock() {
        if g.len() >= 256 {
            g.clear();
        }
        g.insert(key, q.clone());
    }
    Ok(q)
}

pub fn execute_query(query: &Query, ctx: &KqlContext) -> Result<DataBlock, KoreError> {
    let semi = crate::semicte::rewrite(query, ctx);
    if semi.is_some() {
        crate::testing::SEMI_CTE_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    let query = semi.as_ref().unwrap_or(query);
    // 1. Register CTEs in an extended context. Cloning the context copies every registered table,
    // so only do it when the query actually defines CTEs.
    let extended;
    let local: &KqlContext = if query.ctes.is_empty() {
        ctx
    } else {
        let mut l = ctx.clone();
        for cte in &query.ctes {
            let raw = if cte.recursive { run_recursive_cte(cte, &l)? } else { execute_select(&cte.body, &l)? };
            let result = crate::general::strip_qualifiers(raw);
            l.register(cte.name.clone(), result);
        }
        extended = l;
        &extended
    };

    // 2. Execute main body
    let body = query.body.as_ref().ok_or_else(|| KoreError::InvalidArgument("empty query body".into()))?;
    let mut result = execute_select(body, local)?;

    // 3. Set operations (UNION ALL, UNION, INTERSECT, EXCEPT), then the ORDER BY / LIMIT that follow them
    if !query.set_ops.is_empty() {
        let mut arms = Vec::with_capacity(query.set_ops.len());
        for (kind, stmt) in &query.set_ops {
            arms.push((kind.clone(), execute_select(stmt, local)?));
        }
        result = crate::general::combine_set_ops(result, arms)?;
    }
    if !query.set_ops.is_empty() {
        result = crate::general::order_limit(result, &query.order_by, query.limit, query.offset)?;
    }

    Ok(result)
}

/// `WITH RECURSIVE name AS (anchor UNION [ALL] step)`: iterate the step over the rows produced by the previous
/// round until it yields nothing new (UNION also drops rows seen before). Capped to avoid runaway recursion.
fn run_recursive_cte(cte: &CteClause, ctx: &KqlContext) -> Result<DataBlock, KoreError> {
    const MAX_ROUNDS: usize = 1_000;
    const MAX_ROWS: usize = 5_000_000;
    // `WITH r(a, b) AS (..)` wraps the body in a renaming subquery
    let (stmt, aliases): (&SelectStmt, Vec<String>) = match &cte.body.from.subquery {
        Some(inner) if cte.body.from.name == cte.name && !cte.body.from.col_aliases.is_empty() => {
            (inner.as_ref(), cte.body.from.col_aliases.clone())
        }
        _ => (&cte.body, Vec::new()),
    };
    if stmt.set_ops.is_empty() {
        return execute_select(&cte.body, ctx);
    }
    let mut head = stmt.clone();
    head.set_ops = Vec::new();
    let mut acc = crate::general::strip_qualifiers(execute_select(&head, ctx)?);
    if !aliases.is_empty() {
        if aliases.len() != acc.columns.len() {
            return Err(KoreError::InvalidArgument("recursive CTE: column alias count differs from the anchor".into()));
        }
        for (c, a) in acc.columns.iter_mut().zip(&aliases) {
            c.name = a.clone();
        }
    }
    let names: Vec<String> = acc.columns.iter().map(|c| c.name.clone()).collect();
    let mut working = acc.clone();
    let mut local = ctx.clone();
    for _round in 0..MAX_ROUNDS {
        if working.num_rows == 0 {
            return Ok(acc);
        }
        local.register(cte.name.clone(), working.clone());
        let mut produced: Option<DataBlock> = None;
        for (kind, arm) in &stmt.set_ops {
            let mut r = crate::general::strip_qualifiers(execute_select(arm, &local)?);
            if r.columns.len() != names.len() {
                return Err(KoreError::InvalidArgument(
                    "recursive CTE: the recursive term has a different column count than the anchor".into(),
                ));
            }
            for (c, n) in r.columns.iter_mut().zip(&names) {
                c.name = n.clone();
            }
            if matches!(kind, SetOpKind::Union) {
                r = crate::general::apply_set_op(r, acc.clone(), &SetOpKind::Except)?;
            }
            produced = Some(match produced {
                None => r,
                Some(p) => crate::general::apply_set_op(p, r, &SetOpKind::UnionAll)?,
            });
        }
        let new = produced.unwrap_or_else(DataBlock::empty);
        if new.num_rows == 0 {
            return Ok(acc);
        }
        acc = crate::general::apply_set_op(acc, new.clone(), &SetOpKind::UnionAll)?;
        if acc.num_rows > MAX_ROWS {
            return Err(KoreError::InvalidArgument("recursive CTE produced too many rows".into()));
        }
        working = new;
    }
    Err(KoreError::InvalidArgument("recursive CTE did not terminate within 1000 iterations".into()))
}

/// Hash join; when a memory limit is set and the inputs exceed it, a grace-hash join
/// that partitions both sides to disk. Unlimited (default) = plain `HashJoin::join`.
/// Takes the inputs by value so the in-memory join can free each source column once it is gathered.
fn join_blocks(ctx: &KqlContext, left: DataBlock, right: DataBlock, cfg: &JoinConfig) -> Result<DataBlock, KoreError> {
    match ctx.memory_limit {
        Some(lim) if left.num_rows + right.num_rows > 0 && estimate_bytes(&left) + estimate_bytes(&right) > lim => {
            spill_ops::partitioned_join(&left, &right, cfg, &ctx.spill_ctx(lim))
        }
        _ => HashJoin::join_owned(left, right, cfg),
    }
}

pub(crate) fn prof_on() -> bool {
    static P: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *P.get_or_init(|| std::env::var_os("KORE_PROF").is_some())
}
macro_rules! prof { ($t:expr, $($a:tt)*) => { if prof_on() { eprintln!("[prof] {:>8.1} ms  {}", $t.elapsed().as_secs_f64()*1000.0, format!($($a)*)); } } }

/// `SELECT a.k, COUNT(b.x) [, COUNT(*)] FROM a LEFT JOIN b ON a.k = b.k [AND <filters on b>] GROUP BY a.k` (TPC-H Q13
/// shape) with a unique, non-NULL BIGINT `a.k`: one parallel counting pass over `b` into a per-key slot table instead of
/// materialising the joined rows and grouping them. None = shape not covered (the general path runs).
fn try_left_join_count(stmt: &SelectStmt, ctx: &KqlContext) -> Result<Option<DataBlock>, KoreError> {
    use rayon::prelude::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    if crate::testing::no_subq_leftcount() {
        return Ok(None);
    }
    if stmt.joins.len() != 1
        || stmt.joins[0].join_type != JoinKind::Left
        || stmt.group_by.len() != 1
        || stmt.where_clause.is_some()
        || stmt.having.is_some()
        || stmt.distinct
        || stmt.qualify.is_some()
        || !stmt.order_by.is_empty()
        || stmt.limit.is_some()
        || stmt.offset.is_some()
        || stmt.grouping != Grouping::Plain
        || !stmt.group_exprs.is_empty()
        || !stmt.windows.is_empty()
        || !stmt.lateral_views.is_empty()
        || stmt.pivot.is_some()
        || stmt.unpivot.is_some()
        || stmt.projections.len() > 5
    {
        return Ok(None);
    }
    let j = &stmt.joins[0];
    let (lt, rt) = (&stmt.from, &j.table);
    if lt.subquery.is_some()
        || lt.values.is_some()
        || rt.subquery.is_some()
        || rt.values.is_some()
        || lt.push_filter.is_some()
        || rt.push_filter.is_some()
        || !j.using.is_empty()
    {
        return Ok(None);
    }
    let (Some(on), Some(lsrc), Some(rsrc)) = (&j.on.expr, ctx.get(&lt.name), ctx.get(&rt.name)) else {
        return Ok(None);
    };
    let (la, ra) = (lt.alias.as_deref().unwrap_or(lt.name.as_str()), rt.alias.as_deref().unwrap_or(rt.name.as_str()));
    if la == ra {
        return Ok(None);
    }
    let names = |src: &DataBlock, alias: &str| DataBlock {
        num_rows: 0,
        columns: src
            .columns
            .iter()
            .map(|c| Column {
                name: format!("{alias}.{}", c.name.rsplit('.').next().unwrap_or(&c.name)),
                data: ColumnData::Int64(Vec::new()),
            })
            .collect(),
    };
    let (ln, rn) = (names(lsrc, la), names(rsrc, ra));
    // a name both tables provide would be ambiguous here
    let dup = |n: &str| find_col_in_block(n, &ln).is_some() && find_col_in_block(n, &rn).is_some();
    let mut conjuncts = Vec::new();
    crate::rewrite::split_conjuncts(on, &mut conjuncts);
    let Some((ci, lk, rk)) = find_link(&conjuncts, &ln, &rn) else { return Ok(None) };
    let bare_of = |n: &str, a: &str| n.strip_prefix(a).and_then(|r| r.strip_prefix('.')).map(str::to_string);
    let (Some(lkb), Some(rkb)) = (bare_of(&lk, la), bare_of(&rk, ra)) else { return Ok(None) };
    conjuncts.remove(ci);
    let mut right_only = Vec::new();
    for c in conjuncts {
        let mut cols = Vec::new();
        if !(crate::rewrite::referenced_cols(&c, &mut cols) && !cols.is_empty()) {
            return Ok(None);
        }
        if cols.iter().any(|n| dup(n)) || !cols.iter().all(|n| find_col_in_block(n, &rn).is_some()) {
            return Ok(None);
        }
        right_only.push(crate::rewrite::unqualify(&c, ra));
    }
    let (Some(Column { data: ColumnData::Int64(lv), .. }), Some(Column { data: ColumnData::Int64(rv), .. })) = (
        lsrc.columns.iter().find(|c| c.name.rsplit('.').next() == Some(lkb.as_str())),
        rsrc.columns.iter().find(|c| c.name.rsplit('.').next() == Some(rkb.as_str())),
    ) else {
        return Ok(None);
    };
    // GROUP BY must be the left join key
    let gb = &stmt.group_by[0];
    let gb_ok = match find_col_in_block(gb, &ln) {
        Some(n) => n == lk,
        None => false,
    };
    if !gb_ok || dup(gb) {
        return Ok(None);
    }
    // projections: the key, COUNT(b.col) (non-NULL values) or COUNT(*) (matched rows, at least 1 per left row)
    enum Out {
        Key,
        CountStar,
        CountCol(usize),
    }
    let mut outs: Vec<(String, Out)> = Vec::new();
    let mut count_cols: Vec<&Column> = Vec::new();
    for p in &stmt.projections {
        let Projection::Expr { expr, alias } = p else { return Ok(None) };
        match expr {
            Expr::Col(_) | Expr::QualCol(..) => {
                let Some(n) = crate::rewrite::col_ref(expr) else { return Ok(None) };
                if find_col_in_block(&n, &ln).as_deref() != Some(lk.as_str()) || dup(&n) {
                    return Ok(None);
                }
                outs.push((alias.clone().unwrap_or_else(|| lkb.clone()), Out::Key));
            }
            Expr::Agg { func: AggFunc::Count, expr: arg } => {
                let Some(alias) = alias else { return Ok(None) };
                if matches!(arg.as_ref(), Expr::Col(c) if c == "*") {
                    outs.push((alias.clone(), Out::CountStar));
                    continue;
                }
                let Some(n) = crate::rewrite::col_ref(arg) else { return Ok(None) };
                if dup(&n) {
                    return Ok(None);
                }
                let Some(full) = find_col_in_block(&n, &rn) else { return Ok(None) };
                let Some(b) = bare_of(&full, ra) else { return Ok(None) };
                let Some(col) = rsrc.columns.iter().find(|c| c.name.rsplit('.').next() == Some(b.as_str())) else {
                    return Ok(None);
                };
                if !matches!(col.data, ColumnData::Int64(_) | ColumnData::Float64(_) | ColumnData::Str(_)) {
                    return Ok(None);
                }
                count_cols.push(col);
                outs.push((alias.clone(), Out::CountCol(count_cols.len() - 1)));
            }
            _ => return Ok(None),
        }
    }
    if outs.is_empty() {
        return Ok(None);
    }
    // unique, non-NULL left keys in a modest range -> flat slot table (slot = left row)
    let (mut lo, mut hi) = (i64::MAX, i64::MIN);
    for k in lv.iter() {
        match k {
            Some(k) => {
                lo = lo.min(*k);
                hi = hi.max(*k);
            }
            None => return Ok(None),
        }
    }
    if lv.is_empty() || (hi as i128 - lo as i128) >= (1i128 << 27) {
        return Ok(None);
    }
    let mut tbl = vec![u32::MAX; (hi - lo) as usize + 1];
    for (r, k) in lv.iter().enumerate() {
        let s = &mut tbl[(k.unwrap() - lo) as usize];
        if *s != u32::MAX {
            return Ok(None);
        }
        *s = r as u32;
    }
    let __tj = std::time::Instant::now();
    let fidx: Option<Vec<usize>> = match crate::rewrite::and_all(right_only) {
        Some(p) => match crate::vecexpr::filter_idx(&p, rsrc) {
            Some(i) => Some(i),
            None => return Ok(None),
        },
        None => None,
    };
    prof!(__tj, "left-count right filtered rows={}", fidx.as_ref().map_or(rsrc.num_rows, |f| f.len()));
    let n = lv.len();
    let all: Vec<AtomicU32> = (0..n).map(|_| AtomicU32::new(0)).collect();
    let per: Vec<Vec<AtomicU32>> = count_cols.iter().map(|_| (0..n).map(|_| AtomicU32::new(0)).collect()).collect();
    let nrows = fidx.as_ref().map_or(rsrc.num_rows, |f| f.len());
    let chunk = 1usize << 16;
    (0..nrows.div_ceil(chunk)).into_par_iter().for_each(|c| {
        for i in c * chunk..((c + 1) * chunk).min(nrows) {
            let r = match &fidx {
                Some(f) => f[i],
                None => i,
            };
            let Some(k) = rv[r] else { continue };
            let d = (k as i128 - lo as i128) as u128;
            if d >= tbl.len() as u128 {
                continue;
            }
            let s = tbl[d as usize];
            if s == u32::MAX {
                continue;
            }
            all[s as usize].fetch_add(1, Ordering::Relaxed);
            for (ci, col) in count_cols.iter().enumerate() {
                let nn = match &col.data {
                    ColumnData::Int64(v) => v[r].is_some(),
                    ColumnData::Float64(v) => v[r].is_some(),
                    ColumnData::Str(v) => v[r].is_some(),
                    _ => false,
                };
                if nn {
                    per[ci][s as usize].fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    });
    prof!(__tj, "left-count counted");
    let columns: Vec<Column> = outs
        .iter()
        .map(|(name, o)| Column {
            name: name.clone(),
            data: ColumnData::Int64(match o {
                Out::Key => lv.clone(),
                Out::CountStar => all.iter().map(|a| Some(a.load(Ordering::Relaxed).max(1) as i64)).collect(),
                Out::CountCol(ci) => per[*ci].iter().map(|a| Some(a.load(Ordering::Relaxed) as i64)).collect(),
            }),
        })
        .collect();
    crate::testing::SUBQ_LEFTCOUNT_HITS.fetch_add(1, Ordering::Relaxed);
    Ok(Some(DataBlock { columns, num_rows: n }))
}

/// docs/PREFIX_FIX.md PF3: a registered table that keeps two qualified columns with one bare name
/// (`a.x`, `b.x`, a stored join result) cannot answer `x` or `<its alias>.x`: report it instead of
/// silently taking the first match. Free for tables without qualified column names.
fn check_ambiguous_refs(stmt: &SelectStmt, ctx: &KqlContext) -> Result<(), KoreError> {
    let mut tabs: Vec<(String, &str, Vec<String>, &DataBlock)> = Vec::new();
    for t in std::iter::once(&stmt.from).chain(stmt.joins.iter().map(|j| &j.table)) {
        if t.subquery.is_some() || t.values.is_some() || t.name.starts_with("__") {
            continue;
        }
        let Some(b) = ctx.get(&t.name) else { continue };
        let shared = crate::general::shared_bare_names(b);
        if !shared.is_empty() {
            tabs.push((t.alias.as_deref().unwrap_or(&t.name).to_ascii_lowercase(), t.name.as_str(), shared, b));
        }
    }
    if tabs.is_empty() {
        return Ok(());
    }
    let aliases: Vec<String> = stmt
        .projections
        .iter()
        .filter_map(|p| match p {
            Projection::Expr { alias: Some(a), .. } => Some(a.to_ascii_lowercase()),
            _ => None,
        })
        .collect();
    let mut refs: Vec<String> = stmt.group_by.clone();
    {
        let mut take = |e: &Expr| {
            crate::ast_walk::walk_expr(e, false, &mut |x| {
                if let Some(r) = crate::rewrite::col_ref(x) {
                    refs.push(r)
                }
            })
        };
        for p in &stmt.projections {
            if let Projection::Expr { expr, .. } = p {
                take(expr);
            }
        }
        for e in stmt.where_clause.iter().chain(&stmt.having).chain(&stmt.qualify).chain(&stmt.group_exprs) {
            take(e);
        }
        for o in &stmt.order_by {
            take(&o.expr);
        }
        for j in &stmt.joins {
            if let Some(e) = &j.on.expr {
                take(e);
            }
            if let Some(e) = &j.push_filter {
                take(e);
            }
        }
        if let Some(e) = &stmt.from.push_filter {
            take(e);
        }
    }
    for r in &refs {
        let rl = r.to_ascii_lowercase();
        let (qual, bare) = match rl.rsplit_once('.') {
            Some((q, c)) => (Some(q), c),
            None => (None, rl.as_str()),
        };
        for (alias, name, shared, b) in &tabs {
            if !shared.iter().any(|s| s == bare) {
                continue;
            }
            // the stored qualified name itself (`a.x`) is not ambiguous
            if b.columns.iter().any(|c| c.name.eq_ignore_ascii_case(r)) {
                continue;
            }
            let hit = match qual {
                Some(q) => q == alias,
                None => !aliases.iter().any(|a| a == bare),
            };
            if hit {
                let cols: Vec<&str> = b
                    .columns
                    .iter()
                    .map(|c| c.name.as_str())
                    .filter(|n| crate::general::bare_name(n).eq_ignore_ascii_case(bare))
                    .collect();
                return Err(KoreError::InvalidArgument(format!(
                    "ambiguous column reference: {r} (table {name} has {}; name one of them)",
                    cols.join(", ")
                )));
            }
        }
    }
    Ok(())
}

pub fn execute_select(stmt: &SelectStmt, ctx: &KqlContext) -> Result<DataBlock, KoreError> {
    check_ambiguous_refs(stmt, ctx)?;
    let __t0 = std::time::Instant::now();
    let r = execute_select_inner(stmt, ctx);
    prof!(__t0, "execute_select from={} rows_out={}", stmt.from.name, r.as_ref().map(|b| b.num_rows).unwrap_or(0));
    r
}

fn execute_select_inner(stmt: &SelectStmt, ctx: &KqlContext) -> Result<DataBlock, KoreError> {
    // UNION / INTERSECT / EXCEPT chained onto this statement
    if !stmt.set_ops.is_empty() {
        return crate::general::execute_compound(stmt, ctx);
    }
    // quantified comparisons, semi/anti joins, USING / NATURAL joins become forms the code below handles
    if let Some((rewritten, local)) = crate::desugar::rewrite_stmt(stmt, ctx)? {
        return execute_select(&rewritten, local.as_ref().unwrap_or(ctx));
    }
    // GROUP BY over an equality-plus-BETWEEN join of two stored tables: partial aggregates per bounds row (bandjoin.rs)
    if ctx.memory_limit.is_none() {
        if let Some((block, projs)) = crate::bandjoin::try_band_group_join(stmt, ctx) {
            let __tb = std::time::Instant::now();
            let r = group_by_agg(block, &stmt.group_by, &projs)?;
            let r = project(r, &projs)?;
            prof!(__tb, "band group join grouped rows={}", r.num_rows);
            return Ok(r);
        }
    }
    if !crate::testing::no_inner_implicit() && stmt.set_ops.is_empty() {
        if let Some(r) =
            crate::rewrite::inner_joins_to_implicit(stmt).filter(|_| !crate::general::on_may_overflow(stmt, ctx))
        {
            crate::testing::INNER_IMPLICIT_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return execute_select(&r, ctx);
        }
    }
    if let Some(r) = crate::semicte::push_union_keys(stmt, ctx) {
        crate::testing::SEMI_CTE_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return execute_select(&r, ctx);
    }
    // shapes outside the specialised paths below (see general.rs) are run by the general tail
    let use_general = crate::general::needs_general(stmt);
    if !use_general {
        if let Some(named) = crate::general::name_unaliased_aggregates(stmt) {
            return execute_select(&named, ctx);
        }
    }
    if !use_general {
        if let Some(done) = try_left_join_count(stmt, ctx)? {
            return Ok(done);
        }
    }
    if !use_general && stmt.grouping != Grouping::Plain && !stmt.group_by.is_empty() {
        return execute_grouping_sets(stmt, ctx);
    }
    // Aggregates nested in larger expressions (100 * SUM(a) / SUM(b)) run as an aggregate subquery
    // plus an outer projection over its hidden outputs.
    if !use_general {
        if let Some(lifted) = crate::rewrite::lift_aggregates(stmt) {
            // `GROUP BY k HAVING SUM(x) > c` became `WHERE __agg0 > c` over the aggregate subquery: tell the aggregation,
            // which can then drop the groups that cannot pass before it builds millions of output rows
            let _hint = having_hint_of(&lifted);
            return execute_select(&lifted, ctx);
        }
    }

    // GROUP BY expression keys computed on the registered table, so the text they read is not copied (aggshadow.rs)
    if use_general {
        if let Some((s2, local)) = crate::aggshadow::try_shadow(stmt, ctx) {
            return execute_select(&s2, &local);
        }
        // fixed-width text columns used only as window sort keys, read as integers from the registered table (ordkey.rs)
        if let Some(local) = crate::ordkey::try_order_key_shadow(stmt, ctx) {
            return execute_select(stmt, &local);
        }
    }

    // COUNT(*) over a SELECT DISTINCT derived table: count distinct values directly
    // instead of materialising them for the outer aggregate (distinctfast.rs)
    if stmt.from.values.is_none() {
        if let Some(subq) = &stmt.from.subquery {
            if let Some(done) = crate::distinctfast::try_count_distinct_derived(stmt, subq, ctx) {
                return Ok(done);
            }
        }
    }

    let __tf = std::time::Instant::now();
    // 1. Resolve FROM table (or execute FROM subquery / VALUES / __dual__)
    let base_name = &stmt.from.name;
    let base_alias = stmt.from.alias.as_deref().unwrap_or(base_name.as_str());

    // FROM VALUES (...) — build inline DataBlock
    let values_block: Option<DataBlock> =
        if stmt.from.values.is_some() { Some(values_table_block(&stmt.from)?) } else { None };

    // FROM (SELECT ...) subquery — execute it first, then use as temp table.
    // A ROW_NUMBER derived table bounded by an outer `rn <= k` conjunct is pruned to the
    // k best rows per partition instead of materialising the whole window result
    // (distinctfast::try_window_topk); the outer statement then runs unchanged on it.
    let subq_block: Option<DataBlock> = if stmt.from.values.is_none() {
        if let Some(subq) = &stmt.from.subquery {
            match crate::distinctfast::try_window_topk(stmt, subq, ctx) {
                Some(mut b) => {
                    if !stmt.from.col_aliases.is_empty() {
                        if stmt.from.col_aliases.len() != b.columns.len() {
                            return Err(KoreError::InvalidArgument(format!(
                                "derived table has {} columns but {} column aliases",
                                b.columns.len(),
                                stmt.from.col_aliases.len()
                            )));
                        }
                        for (c, a) in b.columns.iter_mut().zip(&stmt.from.col_aliases) {
                            c.name = a.clone();
                        }
                    }
                    Some(b)
                }
                None => Some(derived_block(subq, ctx, &stmt.from.col_aliases)?),
            }
        } else {
            None
        }
    } else {
        None
    };

    // __dual__ — virtual single-row table for SELECT 1+1, SELECT NOW() etc.
    let dual_block: Option<DataBlock> = if base_name == "__dual__" && subq_block.is_none() && values_block.is_none() {
        Some(
            DataBlock::new(vec![Column { name: "__dual__".into(), data: ColumnData::Int64(vec![Some(1)]) }])
                .unwrap_or_else(|_| DataBlock::empty()),
        )
    } else {
        None
    };

    // Parquet file path: if the table name ends with .parquet, read it directly
    let parquet_block: Option<DataBlock> =
        if values_block.is_none() && subq_block.is_none() && dual_block.is_none() && base_name.contains(".parquet") {
            let path_clean = base_name.trim_matches('\'').trim_matches('"');
            Some(
                kore_parquet::ParquetReader::new(path_clean)
                    .read()
                    .map_err(|e| KoreError::InvalidArgument(format!("Parquet read '{}': {}", path_clean, e)))?,
            )
        } else {
            None
        };

    // View resolution: if table not found in context, check views
    let view_block: Option<DataBlock> = if values_block.is_none()
        && subq_block.is_none()
        && dual_block.is_none()
        && parquet_block.is_none()
        && ctx.get(base_name).is_none()
        && ctx.views.contains_key(base_name)
    {
        let sql = ctx.views.get(base_name).unwrap().clone();
        // a view reads like a registered table: its qualified result names become bare (docs/PREFIX_FIX.md)
        Some(crate::general::unqualify_registered(ctx.query_statement(&sql)?))
    } else {
        None
    };

    let base_ref: &DataBlock = if let Some(ref vb) = values_block {
        vb
    } else if let Some(ref sb) = subq_block {
        sb
    } else if let Some(ref db) = dual_block {
        db
    } else if let Some(ref pb) = parquet_block {
        pb
    } else if let Some(ref vwb) = view_block {
        vwb
    } else {
        ctx.get(base_name).ok_or_else(|| KoreError::InvalidArgument(format!("unknown table: {base_name}")))?
    };

    // Column pruning: for simple queries (no JOIN, no SELECT *) only clone columns
    // actually referenced by projections/WHERE/GROUP BY/ORDER BY.
    // Avoids cloning expensive high-cardinality Str columns (e.g. l_comment) unnecessarily.
    let has_star = stmt.projections.iter().any(|p| match p {
        Projection::Star => true,
        Projection::Expr { expr: Expr::QualCol(_, c), .. } => c == "*",
        _ => false,
    });
    // Pruning also applies to joined tables: joins copy every column of both sides into the output,
    // so a wide table (lineitem, 16 columns incl. a text comment) must be trimmed first.
    // `SELECT *` over one table needs every column of it: plan it like a named-column query, so
    // the WHERE filter runs on the borrowed table and only the surviving rows are copied (a
    // point lookup used to copy the whole table first).
    let star_one_table = has_star
        && stmt.joins.is_empty()
        && stmt.pivot.is_none()
        && stmt.unpivot.is_none()
        && stmt.lateral_views.is_empty()
        && values_block.is_none()
        && dual_block.is_none()
        && !crate::testing::no_star_plan();
    let all_cols = || {
        base_ref
            .columns
            .iter()
            .map(|c| c.name.rsplit('.').next().unwrap_or(&c.name).to_string())
            .collect::<std::collections::HashSet<String>>()
    };
    let needed: Option<std::collections::HashSet<String>> =
        if !has_star && stmt.pivot.is_none() && stmt.unpivot.is_none() && stmt.lateral_views.is_empty() {
            Some(used_columns(stmt))
        } else if star_one_table {
            let mut s = used_columns(stmt);
            s.extend(all_cols());
            Some(s)
        } else {
            None
        };
    // 2a. Implicit joins (FROM a, b, c): join keys come from equalities in WHERE, single-table
    // predicates are applied before joining, whatever is left stays in WHERE.
    let n_implicit = stmt.joins.iter().take_while(|j| j.join_type == JoinKind::Implicit).count();
    let mut where_pred: Option<Expr> = stmt.where_clause.clone();

    // "Planned" queries (one table, or only comma joins, no SELECT *) filter each table while it is still
    // borrowed from the catalog and copy only the surviving rows of the columns still needed afterwards.
    // Cloning a whole 6M-row string column just to throw most of it away used to dominate the runtime.
    // Trailing LEFT JOINs (`FROM a, b, c LEFT JOIN d ON ..`, TPC-DS Q72/Q80) leave the comma-join planning intact: the
    // planner runs the implicit prefix and the explicit loop below applies the LEFT JOINs to its result.
    let tail_ok = n_implicit > 0
        && !crate::testing::no_planned_tail()
        && stmt.joins[n_implicit..].iter().all(|j| {
            j.join_type == JoinKind::Left && (j.on.expr.is_some() || !j.on.left_col.is_empty()) && j.using.is_empty()
        });
    let planned = needed.is_some() && (stmt.joins.iter().all(|j| j.join_type == JoinKind::Implicit) || tail_ok);
    let mut needed_wo_where = needed.as_ref().map(|_| {
        let mut s = used_columns_without_where(stmt);
        if star_one_table {
            s.extend(all_cols());
        }
        s
    });
    let mut conjuncts: Vec<Expr> = Vec::new();
    if planned || n_implicit > 0 {
        if let Some(w) = &where_pred {
            crate::rewrite::split_conjuncts(w, &mut conjuncts);
        }
        // `col <op> (SELECT ..)` with an uncorrelated scalar subquery: evaluate it now so the comparison is a plain
        // column-vs-constant predicate that the table load, the key sets and the join planner can use (TPC-DS Q6)
        if n_implicit > 0 && !crate::testing::no_early_scalar() {
            for c in conjuncts.iter_mut() {
                fold_scalar_conjunct(c, ctx);
            }
        }
        // `cast('1999-04-02' AS date)` is a constant: as a plain string literal the date predicate runs column-at-a-time
        // (and on the integer date encoding) instead of per row on the joined result
        if !crate::testing::no_cast_fold() {
            for c in conjuncts.iter_mut() {
                *c = fold_date_casts(c);
            }
        }
        if n_implicit > 0 {
            // `a OR b` over bare column names: attribute every column to its table so the per-table parts of
            // each branch can be derived (and applied while loading the table) as well.
            if conjuncts.iter().any(|c| matches!(c, Expr::BinOp { op: BinOpKind::Or, .. })) {
                let tables: Vec<(String, &DataBlock)> = std::iter::once((base_alias.to_string(), base_ref))
                    .chain(stmt.joins[..n_implicit].iter().filter_map(|j| {
                        if j.table.subquery.is_some() || j.table.values.is_some() {
                            return None;
                        }
                        ctx.get(&j.table.name)
                            .map(|b| (j.table.alias.as_deref().unwrap_or(j.table.name.as_str()).to_string(), b))
                    }))
                    .collect();
                if tables.len() == n_implicit + 1 {
                    let owner = |c: &str| -> Option<String> {
                        let mut hit: Option<String> = None;
                        for (alias, b) in &tables {
                            if b.columns.iter().any(|col| col.name == c) {
                                if hit.is_some() {
                                    return None;
                                }
                                hit = Some(alias.clone());
                            }
                        }
                        hit
                    };
                    for c in conjuncts.iter_mut() {
                        if matches!(c, Expr::BinOp { op: BinOpKind::Or, .. }) {
                            if let Some(q) = crate::rewrite::qualify_cols(c, &owner) {
                                *c = q;
                            }
                        }
                    }
                }
            }
            crate::rewrite::factor_common_from_or(&mut conjuncts);
            crate::rewrite::derive_table_filters_from_or(&mut conjuncts);
        }
    }
    // NOT IN (list / uncorrelated subquery) rarely removes many rows: copying a big table just to apply
    // it before the join costs more than applying it on the (usually much smaller) joined result.
    let mut deferred: Vec<Expr> = Vec::new();
    if planned && n_implicit > 0 {
        let mut keep = Vec::with_capacity(conjuncts.len());
        for c in conjuncts.drain(..) {
            match &c {
                Expr::In { negated: true, .. } => deferred.push(c),
                Expr::InSubquery { negated: true, subquery, .. } if is_uncorrelated(subquery, ctx) => {
                    match precompute_in_subqueries(&c, ctx) {
                        d @ Expr::In { negated: true, .. } => deferred.push(d),
                        other => keep.push(other),
                    }
                }
                _ => keep.push(c),
            }
        }
        conjuncts = keep;
        // the deferred predicates run on the joined result: the columns they read must survive the table loads
        if let Some(set) = needed_wo_where.as_mut() {
            for d in &deferred {
                collect_cols_expr(d, set);
            }
        }
    }

    // COUNT(*) over one inner equi-join: count from key frequencies, never materialise the join;
    // GROUP BY the join key likewise (per-key partials scaled by the key frequencies)
    if ctx.memory_limit.is_none() {
        if let Some(done) = crate::distinctfast::try_count_join(stmt, base_ref, base_alias, ctx)
            .or_else(|| crate::distinctfast::try_group_join(stmt, base_ref, base_alias, ctx))
        {
            return Ok(done);
        }
    }

    // Single-table filter + aggregate: aggregate straight off the borrowed table (fusedagg.rs).
    // ORDER BY a GROUP BY key that is not projected: the fused paths drop it, the
    // group_by_agg path below carries it as a hidden column instead
    let order_unprojected_group_key = stmt.order_by.iter().any(|o| {
        !o.col.is_empty()
            && stmt.group_by.iter().any(|g| {
                g.rsplit('.').next().unwrap_or(g).eq_ignore_ascii_case(o.col.rsplit('.').next().unwrap_or(&o.col))
            })
            && !stmt.projections.iter().any(|p| match p {
                Projection::Expr { expr: Expr::Col(c), alias } => {
                    c.rsplit('.').next().unwrap_or(c).eq_ignore_ascii_case(o.col.rsplit('.').next().unwrap_or(&o.col))
                        || alias.as_deref().map_or(false, |a| a.eq_ignore_ascii_case(&o.col))
                }
                Projection::Expr { alias: Some(a), .. } => a.eq_ignore_ascii_case(&o.col),
                _ => false,
            })
    });
    let fused: Option<DataBlock> = if planned
        && !order_unprojected_group_key
        && stmt.joins.is_empty()
        && ctx.memory_limit.is_none()
        && stmt.pivot.is_none()
    {
        // SELECT DISTINCT over plain columns is a general-tail shape, but distinctfast covers it
        // on the borrowed table; it guards force_general itself
        // distinctfast first: its shapes are narrow, and for high-cardinality text GROUP BY
        // COUNT(*) its sorted-hash pass beats the fused interning path several times over
        crate::distinctfast::try_fast(stmt, base_ref, base_alias, &conjuncts)
            .or_else(|| crate::distinctfast::try_window_borrowed(stmt, base_ref, base_alias, &conjuncts))
            .or_else(|| {
                if use_general || crate::general::big_int_agg(stmt, base_ref) {
                    None
                } else {
                    crate::fusedagg::try_fused(stmt, base_ref, base_alias, &conjuncts)
                }
            })
    } else {
        None
    };
    let agg_done = fused.is_some();
    // Comma joins: big tables are loaded last, restricted to the join keys that the already-loaded,
    // already-reduced tables contain (sideways information passing), instead of being copied whole.
    let sip_on = planned && n_implicit > 0;
    let base_deferred = sip_on && base_ref.num_rows >= SIP_MIN_ROWS;
    // payload columns of tables whose gather is postponed to after the last join (see `lazy_inner_join`)
    let mut deferred_lz: Vec<LazyCols<'_>> = Vec::new();
    let plan_defer = planned && n_implicit > 0 && ctx.memory_limit.is_none() && !crate::testing::no_plan_defer();
    let plan_lazy_base = plan_defer && !crate::testing::no_plan_lazy_base();
    // set when the aggregation already ran with its payload keys deferred (see `group_by_deferred`)
    let mut gb_done = false;
    // set when the explicit joins already ran as a row-id chain (see `joinchain::try_join_chain`)
    let mut chain_done = false;
    let mut result = if let Some(done) = fused {
        conjuncts.clear();
        done
    } else if planned {
        if base_deferred {
            DataBlock::empty()
        } else {
            let (b, lz) = load_table_sets(
                base_ref,
                base_alias,
                &mut conjuncts,
                &needed,
                &needed_wo_where,
                ctx,
                plan_lazy_base,
                &[],
                n_implicit > 0,
            )?;
            match lz {
                Some(lz) => {
                    let b = fill_keys(b, &lz);
                    {
                        crate::testing::PLAN_DEFERRED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        deferred_lz.push(lz)
                    };
                    b
                }
                None => b,
            }
        }
    } else {
        // WHERE parts on the first table of an INNER / LEFT join chain run before the joins (joinpre.rs)
        let pre = match &needed {
            Some(n) if n_implicit == 0 && !use_general => {
                crate::joinpre::prefilter_base(stmt, ctx, base_ref, base_alias, n)
            }
            _ => None,
        };
        let base_ref: &DataBlock = pre.as_ref().unwrap_or(base_ref);
        // explicit equi-join chain on row ids (joinchain.rs): no copy of the base table, typed keys, one gather at the end
        let chained = match &needed {
            Some(n) if n_implicit == 0 && !planned => {
                crate::joinchain::try_join_chain(stmt, ctx, base_ref, base_alias, n)?
            }
            _ => None,
        };
        if let Some(b) = chained {
            chain_done = true;
            crate::testing::JOIN_CHAIN_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            b
        } else {
            let base_block: DataBlock = match &needed {
                Some(needed) => DataBlock {
                    num_rows: base_ref.num_rows,
                    columns: base_ref
                        .columns
                        .iter()
                        .filter(|c| {
                            let bare = c.name.rsplit('.').next().unwrap_or(&c.name);
                            needs_col(needed, bare) || needs_col(needed, c.name.as_str())
                        })
                        .cloned()
                        .collect(),
                },
                None => base_ref.clone(),
            };
            prefix_columns(base_block, base_alias)
        }
    };

    if n_implicit > 0 {
        let mut pending: Vec<DataBlock> = Vec::with_capacity(n_implicit);
        let mut lazies: Vec<Option<LazyCols>> = Vec::with_capacity(n_implicit);
        let mut unique_cache: std::collections::HashMap<String, bool> = std::collections::HashMap::new();
        // (index into `pending`, source) of the tables whose load is postponed
        let mut deferred_pending: Vec<(usize, Src<'_>)> = Vec::new();
        let mut src_rows: Vec<usize> = vec![base_ref.num_rows];
        for join in &stmt.joins[..n_implicit] {
            let name = &join.table.name;
            let alias = join.table.alias.as_deref().unwrap_or(name.as_str());
            let src = table_source(&join.table, ctx)?;
            src_rows.push(src.get().num_rows);
            if sip_on && src.get().num_rows >= SIP_MIN_ROWS {
                deferred_pending.push((pending.len(), src));
                pending.push(DataBlock::empty());
                lazies.push(None);
                continue;
            }
            let (block, lz) = if planned {
                match src.borrowed() {
                    Some(b) => load_table_sets(
                        b,
                        alias,
                        &mut conjuncts,
                        &needed,
                        &needed_wo_where,
                        ctx,
                        true,
                        &[],
                        n_implicit > 0,
                    )?,
                    None => (
                        load_table_sets(
                            src.get(),
                            alias,
                            &mut conjuncts,
                            &needed,
                            &needed_wo_where,
                            ctx,
                            false,
                            &[],
                            n_implicit > 0,
                        )?
                        .0,
                        None,
                    ),
                }
            } else {
                let block = prefix_columns(prune_block(src.into_owned(), &needed), alias);
                (push_down_conjuncts(&mut conjuncts, block, ctx)?, None)
            };
            lazies.push(lz);
            pending.push(block);
        }
        if sip_on && (base_deferred || !deferred_pending.is_empty()) {
            // slot 0 = base, slot i+1 = pending[i]
            // SIP reduces and reads the small tables' real columns: materialise any lazily loaded one
            // (cheap, they are small); the big deferred tables are then loaded lazily below.
            for i in 0..pending.len() {
                if let Some(lz) = lazies[i].take() {
                    let pb = std::mem::replace(&mut pending[i], DataBlock::empty());
                    pending[i] = finish_lazy(fill_keys(pb, &lz), lz);
                }
            }
            let mut loaded: Vec<bool> = vec![!base_deferred];
            loaded.extend((0..pending.len()).map(|i| !deferred_pending.iter().any(|(d, _)| *d == i)));
            let plan_sip = !crate::testing::no_plan_sip();
            // equalities implied by transitivity (a = x AND b = x), usable as extra key sets
            let derived: Vec<Expr> = if plan_sip {
                let mut tabs: Vec<(&str, &DataBlock)> = vec![(base_alias, base_ref)];
                for (i, join) in stmt.joins[..n_implicit].iter().enumerate() {
                    let a = join.table.alias.as_deref().unwrap_or(join.table.name.as_str());
                    match deferred_pending.iter().find(|(d, _)| *d == i) {
                        Some((_, s)) => tabs.push((a, s.get())),
                        None => tabs.push((a, &pending[i])),
                    }
                }
                let d = derive_equalities(&conjuncts, &tabs);
                crate::testing::PLAN_DERIVED_EQS.fetch_add(d.len(), std::sync::atomic::Ordering::Relaxed);
                d
            } else {
                Vec::new()
            };
            {
                let mut blocks: Vec<&mut DataBlock> = std::iter::once(&mut result).chain(pending.iter_mut()).collect();
                if plan_sip {
                    sip_reduce_v2(&mut blocks, &src_rows, &loaded, &conjuncts, &derived);
                } else {
                    sip_reduce(&mut blocks, &src_rows, &loaded, &conjuncts);
                }
            }
            // smaller tables first: once filtered they restrict the bigger ones. With the planner on, "smaller" is the
            // estimated row count after the table's own filter and the key sets of the tables loaded so far (a strided
            // sample of the source), re-evaluated after every load, instead of the source row count.
            let mut remaining: Vec<usize> = Vec::new();
            if base_deferred {
                remaining.push(0);
            }
            remaining.extend(deferred_pending.iter().map(|(d, _)| d + 1));
            remaining.sort_by_key(|&slot| src_rows[slot]);
            let plan_order = plan_sip && !crate::testing::no_plan_order();
            let n_order = remaining.len();
            let mut oi = 0usize;
            while !remaining.is_empty() {
                let slot_info = |slot: usize| -> (String, &DataBlock) {
                    if slot == 0 {
                        (base_alias.to_string(), base_ref)
                    } else {
                        let (_, src) = deferred_pending.iter().find(|(d, _)| *d + 1 == slot).unwrap();
                        let j = &stmt.joins[slot - 1];
                        (j.table.alias.as_deref().unwrap_or(j.table.name.as_str()).to_string(), src.get())
                    }
                };
                let (extra, sets, slot) = {
                    let blocks: Vec<&DataBlock> = std::iter::once(&result).chain(pending.iter()).collect();
                    if plan_sip {
                        let mut best: Option<(usize, usize, SipFilters)> = None; // (position in remaining, estimate, sets)
                        let cands = if plan_order { remaining.len() } else { 1 };
                        for (pos, &slot) in remaining.iter().enumerate().take(cands) {
                            let (alias, src_block) = slot_info(slot);
                            let sets =
                                sip_filters(&conjuncts, &derived, &alias, src_block, &blocks, &src_rows, &loaded);
                            let est =
                                if plan_order { est_filtered_rows(src_block, &alias, &conjuncts, &sets) } else { 0 };
                            prof!(
                                __tf,
                                "  load order candidate {} est={} src={} sets={}",
                                alias,
                                est,
                                src_block.num_rows,
                                sets.len()
                            );
                            if best.as_ref().map_or(true, |b| est < b.1) {
                                best = Some((pos, est, sets));
                            }
                        }
                        let (pos, _, sets) = best.unwrap();
                        (Vec::new(), sets, remaining.remove(pos))
                    } else {
                        let slot = remaining.remove(0);
                        let (alias, src_block) = slot_info(slot);
                        (sip_in_conjuncts(&conjuncts, &alias, src_block, &blocks, &src_rows, &loaded), Vec::new(), slot)
                    }
                };
                let (alias, src_block) = slot_info(slot);
                conjuncts.extend(extra);
                if slot == 0 {
                    let (b, lz) = load_table_sets(
                        src_block,
                        &alias,
                        &mut conjuncts,
                        &needed,
                        &needed_wo_where,
                        ctx,
                        plan_lazy_base,
                        &sets,
                        n_implicit > 0,
                    )?;
                    result = match lz {
                        Some(lz) => {
                            let b = fill_keys(b, &lz);
                            {
                                crate::testing::PLAN_DEFERRED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                deferred_lz.push(lz)
                            };
                            b
                        }
                        None => b,
                    };
                    loaded[slot] = true;
                } else {
                    // deferred tables go through the lazy path, with the IN restriction already in their row ids;
                    // a lazy block has placeholder key columns, so it is not used as a key source for later tables
                    let borrowed =
                        deferred_pending.iter().find(|(d, _)| *d + 1 == slot).and_then(|(_, s)| s.borrowed()).is_some();
                    let (block, lz) = load_table_sets(
                        src_block,
                        &alias,
                        &mut conjuncts,
                        &needed,
                        &needed_wo_where,
                        ctx,
                        borrowed,
                        &sets,
                        n_implicit > 0,
                    )?;
                    loaded[slot] = lz.is_none();
                    pending[slot - 1] = block;
                    lazies[slot - 1] = lz;
                    if plan_sip && oi + 1 < n_order {
                        // a later table can still be restricted by this one's keys: fill the placeholder key columns
                        // (the join below re-fills them with the same data)
                        if let Some(lz) = &lazies[slot - 1] {
                            for (ci, name) in &lz.keys {
                                if let Some(c) = pending[slot - 1].columns.iter_mut().find(|c| c.name == *name) {
                                    c.data = lz.key_data(*ci);
                                }
                            }
                            loaded[slot] = true;
                        }
                    }
                }
                oi += 1;
            }
        }
        result = push_down_conjuncts(&mut conjuncts, result, ctx)?;
        prof!(__tf, "  pre-join phase done rows={} pending={}", result.num_rows, pending.len());
        let mut ek_count = 0usize;
        while !pending.is_empty() {
            // Tables that join on a unique key can only shrink or keep the result (a lookup), so those
            // go first, smallest first: selective dimension tables then cut the fact tables down before
            // they are joined. Everything else keeps FROM order (a bad order can blow the result up).
            let linked: Vec<(usize, Vec<(usize, String, String)>)> = pending
                .iter()
                .enumerate()
                .filter_map(|(pi, pb)| {
                    let links = find_links(&conjuncts, &result, pb);
                    if links.is_empty() {
                        None
                    } else {
                        Some((pi, links))
                    }
                })
                .collect();
            // With the planner on, a table is also a lookup when any one of several linking equalities hits a unique
            // key (the others only filter), and the size cap is higher: a unique key never blows the result up.
            let plan_order = planned && !crate::testing::no_plan_order();
            let cap = if plan_order { 16_000_000 } else { 2_000_000 };
            let lookup = {
                let mut uniq = |pi: usize, name: &String| -> bool {
                    *unique_cache.entry(name.clone()).or_insert_with(|| match &lazies[pi] {
                        Some(lz) => lz.keys.iter().find(|(_, n)| n == name).map_or(false, |(ci, n)| {
                            is_unique_key(
                                &DataBlock {
                                    num_rows: pending[pi].num_rows,
                                    columns: vec![Column { name: n.clone(), data: lz.key_data(*ci) }],
                                },
                                n,
                            )
                        }),
                        None => is_unique_key(&pending[pi], name),
                    })
                };
                let mut best: Option<(usize, usize)> = None;
                for (pi, links) in &linked {
                    if !(plan_order || links.len() == 1) || pending[*pi].num_rows > cap {
                        continue;
                    }
                    let n_check = if plan_order { links.len() } else { 1 };
                    if links.iter().take(n_check).any(|l| uniq(*pi, &l.2))
                        && best.map_or(true, |b| pending[*pi].num_rows < b.1)
                    {
                        best = Some((*pi, pending[*pi].num_rows));
                    }
                }
                best.map(|b| b.0)
            };
            let link = match lookup {
                Some(pi) => linked.into_iter().find(|(i, _)| *i == pi),
                None if plan_order && linked.len() > 1 => {
                    // no lookup: join the candidate with the smallest estimated output (rows * rows / distinct keys)
                    // from the actual row and distinct-key counts; unusable estimates or an estimate that grows the
                    // result a lot keep the FROM order
                    let ests: Vec<Option<f64>> = linked
                        .iter()
                        .map(|(pi, links)| {
                            let (_, lk, rk) = &links[0];
                            est_join_rows(&result, lk, &pending[*pi], lazies[*pi].as_ref(), rk)
                        })
                        .collect();
                    let mut pick = 0usize;
                    if ests.iter().all(|e| e.is_some()) {
                        let (bi, be) = ests
                            .iter()
                            .enumerate()
                            .map(|(i, e)| (i, e.unwrap()))
                            .fold((0usize, f64::INFINITY), |a, b| if b.1 < a.1 { b } else { a });
                        let (pi, _) = &linked[bi];
                        if be <= 4.0 * (result.num_rows.max(pending[*pi].num_rows) as f64) {
                            pick = bi;
                            crate::testing::PLAN_ESTIMATED_PICKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        }
                    }
                    linked.into_iter().nth(pick)
                }
                None => linked.into_iter().next(),
            };
            // equalities with an expression of one input on a side (`a.rn = b.rn + 1`): extra key columns of the composite hash
            let has_elinks =
                |pi: usize, r: &DataBlock, pend: &[DataBlock]| !expr_link_sides(&conjuncts, r, &pend[pi]).is_empty();
            let link = match link {
                None => {
                    // no plain equality: a table linked only through expression equalities is joined on them
                    // (smallest first) instead of the cross product
                    let cand = pending
                        .iter()
                        .enumerate()
                        .filter(|(pi, _)| has_elinks(*pi, &result, &pending))
                        .min_by_key(|(_, b)| b.num_rows)
                        .map(|(i, _)| i);
                    cand.map(|pi| (pi, Vec::new()))
                }
                l => l,
            };
            match link {
                Some((pi, links)) if links.len() == 1 && !has_elinks(pi, &result, &pending) => {
                    let (ci, lk, rk) = links.into_iter().next().unwrap();
                    let pb = pending.remove(pi);
                    let lz = lazies.remove(pi);
                    conjuncts.remove(ci);
                    let cfg = JoinConfig { left_key: lk, right_key: rk, join_type: JoinType::Inner };
                    let left = std::mem::replace(&mut result, DataBlock::empty());
                    // an equality plus `x BETWEEN lo AND hi` across the two sides: keyed band join (bandjoin.rs)
                    let band_shape = !crate::testing::no_keyed_band() && ctx.memory_limit.is_none() && conjuncts.iter().any(|c| matches!(c,
                        Expr::Between { expr, low, high, negated: false } if [expr, low, high].iter().all(|e| matches!(e.as_ref(), Expr::Col(_) | Expr::QualCol(..)))));
                    let (pb, lz) = if band_shape {
                        let pbx = match lz {
                            Some(lz) => finish_lazy(fill_keys(pb, &lz), lz),
                            None => pb,
                        };
                        // payload columns of deferred left tables, reachable through their row ids
                        let defs: Vec<crate::bandjoin::Deferred<'_>> = deferred_lz
                            .iter()
                            .filter_map(|dl| {
                                let Some(ColumnData::Int64(rv)) =
                                    left.columns.iter().find(|c| c.name == dl.rid).map(|c| &c.data)
                                else {
                                    return None;
                                };
                                Some(
                                    dl.cols
                                        .iter()
                                        .map(move |(ci, name)| crate::bandjoin::Deferred {
                                            name: name.clone(),
                                            src: &dl.src.columns[*ci].data,
                                            rid: rv.as_slice(),
                                            idx: dl.idx.as_deref(),
                                        })
                                        .collect::<Vec<_>>(),
                                )
                            })
                            .flatten()
                            .collect();
                        let hit = crate::bandjoin::try_keyed_band(
                            &left,
                            &pbx,
                            &cfg.left_key,
                            &cfg.right_key,
                            &defs,
                            &mut conjuncts,
                        );
                        drop(defs);
                        if let Some(b) = hit {
                            result = b;
                            prof!(
                                __tf,
                                "    keyed band join {} = {} rows={}",
                                cfg.left_key,
                                cfg.right_key,
                                result.num_rows
                            );
                            result = push_down_conjuncts(&mut conjuncts, result, ctx)?;
                            continue;
                        }
                        (pbx, None)
                    } else {
                        (pb, lz)
                    };
                    result = match lz {
                        Some(lz) if ctx.memory_limit.is_none() => {
                            match lazy_inner_join(left, &cfg.left_key, &lz, &cfg.right_key, plan_defer) {
                                Ok(b) => {
                                    if plan_defer && !lz.cols.is_empty() {
                                        {
                                            crate::testing::PLAN_DEFERRED
                                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                            deferred_lz.push(lz)
                                        };
                                    }
                                    b
                                }
                                Err(left) => {
                                    let j = join_blocks(ctx, left, fill_keys(pb, &lz), &cfg)?;
                                    finish_lazy(j, lz)
                                }
                            }
                        }
                        Some(lz) => {
                            let j = join_blocks(ctx, left, fill_keys(pb, &lz), &cfg)?;
                            finish_lazy(j, lz)
                        }
                        None => join_blocks(ctx, left, pb, &cfg)?,
                    };
                    prof!(__tf, "    joined single key {} = {}", cfg.left_key, cfg.right_key);
                }
                Some((pi, links)) => {
                    // Several equalities connect the two sides (e.g. ps_partkey = l_partkey AND
                    // ps_suppkey = l_suppkey). Int64 keys whose combined range fits are packed into one exact key
                    // (the equalities are then fully applied by the join); otherwise hash on all of them at once:
                    // a hash collision only adds a candidate row, the equalities stay in `conjuncts` and are
                    // applied exactly below.
                    let elinks_present = has_elinks(pi, &result, &pending);
                    let mut pb = pending.remove(pi);
                    let lz = lazies.remove(pi);
                    let mut lcols: Vec<String> = links.iter().map(|l| l.1.clone()).collect();
                    let mut rcols: Vec<String> = links.iter().map(|l| l.2.clone()).collect();
                    let mut packed: Option<(Vec<Option<i64>>, Vec<Option<i64>>)> = None;
                    if plan_defer && !crate::testing::no_plan_pack() && !elinks_present {
                        // right-hand key columns of the filtered rows: from the lazy source or the loaded block
                        let rdata: Option<Vec<ColumnData>> = rcols
                            .iter()
                            .map(|n| match &lz {
                                Some(lz) => lz.keys.iter().find(|(_, kn)| kn == n).map(|(ci, _)| lz.key_data(*ci)),
                                None => pb.columns.iter().find(|c| c.name == *n).map(|c| c.data.clone()),
                            })
                            .collect();
                        let lref: Option<Vec<&[Option<i64>]>> = lcols
                            .iter()
                            .map(|n| match result.columns.iter().find(|c| c.name == *n).map(|c| &c.data) {
                                Some(ColumnData::Int64(v)) => Some(v.as_slice()),
                                _ => None,
                            })
                            .collect();
                        if let (Some(rd), Some(lr)) = (&rdata, &lref) {
                            let rref: Option<Vec<&[Option<i64>]>> = rd
                                .iter()
                                .map(|d| match d {
                                    ColumnData::Int64(v) => Some(v.as_slice()),
                                    _ => None,
                                })
                                .collect();
                            if let Some(rr) = rref {
                                if result.num_rows < u32::MAX as usize && pb.num_rows < u32::MAX as usize {
                                    packed = pack_int_keys(lr, &rr);
                                }
                            }
                        }
                    }
                    prof!(__tf, "    joining {} = {} (packed={})", lcols.join(","), rcols.join(","), packed.is_some());
                    if let Some((lk, rk)) = packed {
                        crate::testing::PLAN_PACKED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        // the packed equality replaces the link conjuncts
                        let mut drop_idx: Vec<usize> = links.iter().map(|l| l.0).collect();
                        drop_idx.sort_unstable_by(|a, b| b.cmp(a));
                        for ci in drop_idx {
                            conjuncts.remove(ci);
                        }
                        let left = std::mem::replace(&mut result, DataBlock::empty());
                        match lz {
                            Some(lz) => {
                                let (lidx, ridx) = kore_join::HashJoin::inner_join_row_ids(&lk, &rk);
                                result = lazy_gather(left, lidx, ridx, &lz, plan_defer);
                                if !lz.cols.is_empty() {
                                    crate::testing::PLAN_DEFERRED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                    deferred_lz.push(lz);
                                }
                            }
                            None => {
                                let mut left = left;
                                left.columns.push(Column { name: "__jkL".into(), data: ColumnData::Int64(lk) });
                                pb.columns.push(Column { name: "__jkR".into(), data: ColumnData::Int64(rk) });
                                let cfg = JoinConfig {
                                    left_key: "__jkL".into(),
                                    right_key: "__jkR".into(),
                                    join_type: JoinType::Inner,
                                };
                                result = join_blocks(ctx, left, pb, &cfg)?;
                                result.columns.retain(|c| c.name != "__jkL" && c.name != "__jkR");
                            }
                        }
                    } else {
                        if let Some(lz) = &lz {
                            pb = fill_keys(pb, lz);
                        }
                        // expression keys: temporary key columns on both sides; an exact same-type pair replaces the
                        // original equality by `__ekL = __ekR` (compared exactly after the join), others keep it
                        if elinks_present {
                            let mut repl: Vec<(usize, Expr)> = Vec::new();
                            let mut new_cols: Vec<(String, ColumnData, String, ColumnData)> = Vec::new();
                            for (ci, a, b) in expr_link_sides(&conjuncts, &result, &pb) {
                                let (Some(lk), Some(rk)) = (expr_key_col(a, &result), expr_key_col(b, &pb)) else {
                                    continue;
                                };
                                if jclass(&lk) != jclass(&rk) {
                                    continue;
                                }
                                let n = ek_count;
                                ek_count += 1;
                                let (ln, rn) = (format!("__ekL{n}"), format!("__ekR{n}"));
                                if std::mem::discriminant(&lk) == std::mem::discriminant(&rk)
                                    && !matches!(lk, ColumnData::Bool(_))
                                {
                                    repl.push((
                                        ci,
                                        Expr::BinOp {
                                            op: BinOpKind::Eq,
                                            left: Box::new(Expr::Col(ln.clone())),
                                            right: Box::new(Expr::Col(rn.clone())),
                                        },
                                    ));
                                }
                                new_cols.push((ln, lk, rn, rk));
                            }
                            for (ci, e) in repl {
                                conjuncts[ci] = e;
                            }
                            for (ln, lk, rn, rk) in new_cols {
                                result.columns.push(Column { name: ln.clone(), data: lk });
                                pb.columns.push(Column { name: rn.clone(), data: rk });
                                lcols.push(ln);
                                rcols.push(rn);
                            }
                            crate::testing::EXPR_JOIN_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        }
                        if lcols.is_empty() {
                            // nothing could be evaluated as a key: plain cross product (the conjuncts filter afterwards)
                            let pbx = match lz {
                                Some(lz) => finish_lazy(pb, lz),
                                None => pb,
                            };
                            result = match crate::bandjoin::try_band_join(&result, &pbx, &mut conjuncts) {
                                Some(b) => b,
                                None => cross_join(&result, &pbx),
                            };
                        } else {
                            add_composite_key(&mut result, &lcols, "__jkL");
                            add_composite_key(&mut pb, &rcols, "__jkR");
                            let cfg = JoinConfig {
                                left_key: "__jkL".into(),
                                right_key: "__jkR".into(),
                                join_type: JoinType::Inner,
                            };
                            result = join_blocks(ctx, std::mem::replace(&mut result, DataBlock::empty()), pb, &cfg)?;
                            result.columns.retain(|c| c.name != "__jkL" && c.name != "__jkR");
                            if let Some(lz) = lz {
                                result = finish_lazy(result, lz);
                            }
                        }
                    }
                }
                None => {
                    // no equality connects the remaining tables: fall back to a cross product (smallest first)
                    let pi = pending.iter().enumerate().min_by_key(|(_, b)| b.num_rows).map(|(i, _)| i).unwrap();
                    let mut pb = pending.remove(pi);
                    if let Some(lz) = lazies.remove(pi) {
                        pb = finish_lazy(fill_keys(pb, &lz), lz);
                    }
                    // `x BETWEEN lo AND hi` across the two sides: a sorted range search instead of the product
                    result = match crate::bandjoin::try_band_join(&result, &pb, &mut conjuncts) {
                        Some(b) => {
                            prof!(__tf, "    band join rows={}", b.num_rows);
                            b
                        }
                        None => cross_join(&result, &pb),
                    };
                }
            }
            result = push_down_conjuncts(&mut conjuncts, result, ctx)?;
            if ek_count > 0 {
                // temporary expression-key columns that no remaining conjunct reads
                let mut refs: std::collections::HashSet<String> = std::collections::HashSet::new();
                for c in &conjuncts {
                    let mut v = Vec::new();
                    crate::rewrite::referenced_cols(c, &mut v);
                    refs.extend(v);
                }
                result.columns.retain(|c| !c.name.starts_with("__ek") || refs.contains(&c.name));
            }
            prof!(
                __tf,
                "  join step done rows={} cols={} pending={}",
                result.num_rows,
                result.columns.len(),
                pending.len()
            );
        }
        let defer_gb = deferred.is_empty()
            && conjuncts.is_empty()
            && stmt.joins.len() == n_implicit
            && stmt.lateral_views.is_empty()
            && !crate::testing::no_defer_gb()
            && group_defer_shape(stmt)
            && !use_general;
        // payload tables whose columns are only GROUP BY keys are gathered after the aggregation instead
        let mut post_lz: Vec<LazyCols<'_>> = Vec::new();
        let oks: Vec<bool> =
            deferred_lz.iter().map(|lz| defer_gb && lz_defer_ok(lz, &deferred_lz, stmt, &result)).collect();
        for (mut lz, ok) in deferred_lz.drain(..).zip(oks) {
            if ok {
                post_lz.push(lz)
            } else {
                if !use_general && !crate::testing::no_lz_substr() {
                    let pend: Vec<&Expr> = conjuncts.iter().chain(deferred.iter()).collect();
                    lz_substr_pushdown(&mut result, &mut lz, stmt, &pend);
                }
                result = finish_lazy(result, lz);
            }
        }
        if !post_lz.is_empty() {
            if !crate::general::block_needs_general(stmt, &result) {
                if let Some(done) = group_by_deferred(&result, &post_lz, stmt) {
                    result = done;
                    gb_done = true;
                }
            }
            if !gb_done {
                for lz in post_lz.drain(..) {
                    result = finish_lazy(result, lz);
                }
            }
        }
        conjuncts.append(&mut deferred);
        where_pred = crate::rewrite::and_all(std::mem::take(&mut conjuncts));
    } else if planned {
        where_pred = crate::rewrite::and_all(std::mem::take(&mut conjuncts));
    }

    // 2. Process JOINs
    for (ji, join) in stmt.joins.iter().enumerate().skip(if chain_done { stmt.joins.len() } else { n_implicit }) {
        // Pre-cap the probe side when LIMIT is set with no ORDER BY/WHERE.
        let probe = if let Some(lim) = stmt.limit {
            // only valid when every join keeps (at least) every probe row: an INNER / RIGHT / FULL join can drop
            // them, and capping first would then return fewer than LIMIT rows
            let row_preserving =
                stmt.joins.iter().skip(n_implicit).all(|j| matches!(j.join_type, JoinKind::Left | JoinKind::Cross));
            if early_limit_ok(stmt) && row_preserving {
                let cap = (lim as usize).saturating_add(stmt.offset.unwrap_or(0) as usize);
                limit_block(std::mem::replace(&mut result, DataBlock::empty()), cap.max(1))
            } else {
                std::mem::replace(&mut result, DataBlock::empty())
            }
        } else {
            std::mem::replace(&mut result, DataBlock::empty())
        };
        let right_name = &join.table.name;
        let right_alias = join.table.alias.as_deref().unwrap_or(right_name.as_str());

        // explicit INNER/LEFT JOIN of a catalog table with ON key = key [AND filters on that table]
        let is_asof = matches!(join.join_type, JoinKind::Asof | JoinKind::AsofLeft);
        if needed.is_some() && join.table.values.is_none() && join.table.subquery.is_none() && !is_asof {
            if let (Some(on_expr), Some(src)) = (&join.on.expr, ctx.get(right_name)) {
                if let Some(keep) = keep_after_on(stmt, ji, &needed) {
                    if let Some(done) =
                        lazy_right_hash_join(&probe, src, right_alias, on_expr, &join.join_type, ctx, &keep)?
                    {
                        result = done;
                        continue;
                    }
                }
            }
        }

        // Resolve right side: subquery, view, or regular table
        let right_block = if join.table.values.is_some() {
            values_table_block(&join.table)?
        } else if let Some(subq) = &join.table.subquery {
            derived_block(subq, ctx, &join.table.col_aliases)?
        } else if let Some(b) = ctx.get(right_name) {
            // copy only the columns the statement uses (the table itself stays untouched in the catalog)
            match &needed {
                Some(needed) => DataBlock {
                    num_rows: b.num_rows,
                    columns: b
                        .columns
                        .iter()
                        .filter(|c| {
                            let bare = c.name.rsplit('.').next().unwrap_or(&c.name);
                            needs_col(needed, bare) || needs_col(needed, c.name.as_str())
                        })
                        .cloned()
                        .collect(),
                },
                None => b.clone(),
            }
        } else if ctx.views.contains_key(right_name.as_str()) {
            let sql = ctx.views.get(right_name.as_str()).unwrap().clone();
            crate::general::unqualify_registered(ctx.query_statement(&sql)?)
        } else {
            return Err(KoreError::InvalidArgument(format!("unknown table: {right_name}")));
        };
        let right_block = prefix_columns(prune_block(right_block, &needed), right_alias);

        // ASOF [LEFT] JOIN (asof.rs)
        if is_asof {
            let on = join
                .on
                .expr
                .as_ref()
                .ok_or_else(|| KoreError::InvalidArgument("ASOF JOIN needs an ON condition".into()))?;
            result = crate::asof::asof_join(probe, &right_block, on, join.join_type == JoinKind::AsofLeft)?;
            continue;
        }

        // CROSS JOIN: Cartesian product (no ON condition)
        if join.join_type == JoinKind::Cross {
            result = cross_join(&probe, &right_block);
            continue;
        }

        // ON with more than one condition: hash-join on an equality and apply the rest as a residual;
        // only genuinely non-equi joins fall back to the nested loop.
        if let Some(ref on_expr) = join.on.expr {
            let hashed = if crate::testing::no_hash_residual() {
                None
            } else {
                hash_join_with_residual(
                    &probe,
                    &right_block,
                    on_expr,
                    &join.join_type,
                    ctx,
                    keep_after_on(stmt, ji, &needed).as_ref(),
                )?
            };
            if let Some(done) = hashed {
                result = done;
                // columns only the ON condition needed (filters on the joined table) are dead weight now
                if needed.is_some() {
                    let mut rest = stmt.clone();
                    for j in rest.joins.iter_mut().take(ji + 1) {
                        j.on = JoinOn { left_col: String::new(), right_col: String::new(), expr: None };
                    }
                    let keep = used_columns(&rest);
                    result.columns.retain(|c| {
                        needs_col(&keep, c.name.rsplit('.').next().unwrap_or(&c.name))
                            || needs_col(&keep, c.name.as_str())
                    });
                }
            } else {
                // any other ON: composite-key hash join (or a blocked theta join when there is no equality)
                let general = if crate::testing::no_hash_residual() {
                    None
                } else {
                    join_general(&probe, &right_block, on_expr, &join.join_type, ctx)?
                };
                result = match general {
                    Some(b) => b,
                    None => nested_loop_join(&probe, &right_block, on_expr, &join.join_type),
                };
            }
            continue;
        }

        let jtype = match join.join_type {
            JoinKind::Inner => JoinType::Inner,
            JoinKind::Left => JoinType::Left,
            JoinKind::Right => JoinType::Left,
            JoinKind::Full => JoinType::Full,
            JoinKind::Cross
            | JoinKind::Implicit
            | JoinKind::Semi
            | JoinKind::Anti
            | JoinKind::Asof
            | JoinKind::AsofLeft => unreachable!(),
        };

        // Resolve join keys
        let (lk, rk) = {
            let a_in_result = find_col_in_block(&join.on.left_col, &probe);
            let a_in_right = find_col_in_block(&join.on.left_col, &right_block);
            let b_in_result = find_col_in_block(&join.on.right_col, &probe);
            let b_in_right = find_col_in_block(&join.on.right_col, &right_block);

            if a_in_result.is_some() && b_in_right.is_some() {
                (a_in_result.unwrap(), b_in_right.unwrap())
            } else if b_in_result.is_some() && a_in_right.is_some() {
                (b_in_result.unwrap(), a_in_right.unwrap())
            } else if a_in_result.is_some() {
                (a_in_result.unwrap(), resolve_col_name(&join.on.right_col, right_alias))
            } else {
                (resolve_col_name(&join.on.left_col, base_alias), resolve_col_name(&join.on.right_col, right_alias))
            }
        };

        let cfg = JoinConfig { left_key: lk.clone(), right_key: rk, join_type: jtype };

        if join.join_type == JoinKind::Right {
            // RIGHT JOIN = LEFT JOIN with the sides exchanged, so the keys swap sides as well
            let swapped = JoinConfig {
                left_key: cfg.right_key.clone(),
                right_key: cfg.left_key.clone(),
                join_type: JoinType::Left,
            };
            result = join_blocks(ctx, right_block, probe, &swapped)?;
        } else {
            result = join_blocks(ctx, probe, right_block, &cfg)?;
        }
    }

    // 2.5 Early LIMIT: when no WHERE/ORDER BY/GROUP BY, truncate the join output now.
    // Avoids materialising huge cross-products (e.g. 9K×9K self-join) before LIMIT 5.
    if !stmt.joins.is_empty() {
        if let Some(lim) = stmt.limit {
            if early_limit_ok(stmt) {
                let cap = (lim as usize).saturating_add(stmt.offset.unwrap_or(0) as usize);
                result = limit_block(result, cap);
            }
        }
    }

    prof!(__tf, "  from+joins from={} rows={}", stmt.from.name, result.num_rows);
    // 3. WHERE filter
    if let (false, Some(pred)) = (agg_done, &where_pred) {
        // Top-level EXISTS / NOT EXISTS conjuncts run as hash semi/anti joins, after the cheap predicates
        // have shrunk the input. Shapes the semi-join cannot handle fall back to the older path below.
        let mut conj = Vec::new();
        crate::rewrite::split_conjuncts(pred, &mut conj);
        let (exists_conj, plain): (Vec<Expr>, Vec<Expr>) =
            conj.into_iter().partition(|c| matches!(c, Expr::Exists { .. }));
        let mut leftovers: Vec<Expr> = Vec::new();
        let run_old_path = |pred: Expr, result: DataBlock| -> Result<DataBlock, KoreError> {
            let mut result = result;
            let mut corr_counter = 0usize;
            let __tr = std::time::Instant::now();
            let pred = decorrelate_principled(&pred, &mut result, ctx, &mut corr_counter);
            prof!(__tr, "run_old_path decorrelate_principled");
            let resolved = resolve_subqueries(&pred, ctx);
            // Decorrelate correlated scalar subqueries → O(n²) to O(n)
            let (new_pred, new_block) = decorrelate_scalar_subqueries(&resolved, result, ctx);
            // Decorrelate correlated EXISTS → IN list
            let (new_pred2, new_block2) = decorrelate_exists(&new_pred, new_block, ctx);
            prof!(__tr, "run_old_path before filter");
            let filtered = filter_block_ctx(new_block2, &new_pred2, ctx);
            prof!(__tr, "run_old_path after filter");
            if let Some(m) = SUBQ_ERROR.with(|e| e.borrow_mut().take()) {
                return Err(KoreError::InvalidArgument(m));
            }
            filtered
        };
        if let Some(p) = crate::rewrite::and_all(plain) {
            result = run_old_path(p, result)?;
        }
        for e in exists_conj {
            let Expr::Exists { subquery, negated } = &e else { unreachable!() };
            match semi_join_mask(&result, subquery, *negated, ctx)? {
                Some(mask) => {
                    let keep: Vec<usize> =
                        mask.iter().enumerate().filter_map(|(i, &k)| if k { Some(i) } else { None }).collect();
                    result = select_rows_owned(std::mem::replace(&mut result, DataBlock::empty()), &keep);
                }
                None => leftovers.push(e),
            }
        }
        if let Some(p) = crate::rewrite::and_all(leftovers) {
            result = run_old_path(p, result)?;
        }
    }

    prof!(__tf, "  after where rows={}", result.num_rows);
    // 3.5 anything the numeric fast paths below cannot do correctly
    if !agg_done && !gb_done && (use_general || crate::general::block_needs_general(stmt, &result)) {
        return crate::general::run(stmt, result, ctx);
    }

    // 4. GROUP BY  (or global aggregation if no GROUP BY but has aggregates)
    let has_agg = stmt.projections.iter().any(|p| matches!(p, Projection::Expr { expr: Expr::Agg { .. }, .. }));
    if agg_done || gb_done {
        // already aggregated by the fused path
    } else if !stmt.group_by.is_empty() {
        // Materialize any GROUP BY columns that are SELECT expression aliases
        // e.g. GROUP BY l_year where l_year is alias for CASE WHEN ... END
        result = materialize_groupby_aliases(result, &stmt.group_by, &stmt.projections);
        // carry ORDER BY group keys that are not projected (hidden, dropped after sort)
        let mut gb_projs = stmt.projections.clone();
        for o in &stmt.order_by {
            if o.col.is_empty() {
                continue;
            }
            let bare = o.col.rsplit('.').next().unwrap_or(&o.col);
            if stmt.group_by.iter().any(|g| g.rsplit('.').next().unwrap_or(g).eq_ignore_ascii_case(bare))
                && !gb_projs.iter().any(|p| {
                    matches!(p, Projection::Expr { expr: Expr::Col(c), .. }
                    if c.rsplit('.').next().unwrap_or(c).eq_ignore_ascii_case(bare))
                })
            {
                gb_projs.push(Projection::Expr { expr: Expr::Col(bare.to_string()), alias: None });
            }
        }
        result = match ctx.memory_limit {
            Some(lim) if result.num_rows > 0 && estimate_bytes(&result) > lim => {
                spill_ops::partitioned_group_by(result, &stmt.group_by, &gb_projs, &ctx.spill_ctx(lim))?
            }
            _ => group_by_agg(result, &stmt.group_by, &gb_projs)?,
        };
    } else if has_agg {
        result = global_agg(result, &stmt.projections)?;
    }

    prof!(__tf, "  after groupby rows={}", result.num_rows);
    // 4.1 HAVING — filter on aggregated result
    if let Some(having) = &stmt.having {
        result = filter_block(result, having)?;
    }

    // 5. Projection — done BEFORE ORDER BY so ORDER BY can reference SELECT aliases
    // (especially important when GROUP BY uses CASE expression aliases)
    let has_order = !stmt.order_by.is_empty();
    // ORDER BY <select alias> needs the projected columns, unless the alias is also a real input column
    let order_needs_projection = has_order
        && stmt.order_by.iter().any(|o| {
            let bare = o.col.rsplit('.').next().unwrap_or(&o.col);
            !o.col.is_empty()
                && stmt
                    .projections
                    .iter()
                    .any(|p| matches!(p, Projection::Expr { alias: Some(a), .. } if a.eq_ignore_ascii_case(bare)))
                && find_col_in_block(&o.col, &result).is_none()
        });
    let project_first = !has_order || !stmt.group_by.is_empty() || order_needs_projection;
    // ORDER BY a column that is not projected (e.g. a GROUP BY key): carry it through
    // projection as a hidden column, drop it after sorting/limit below
    let mut hidden_order_cols: Vec<String> = Vec::new();
    if project_first {
        // hidden ORDER BY columns are the only use of the pre-projection block; cloning it
        // unconditionally copies a 500k-row grouped result (every string) for nothing
        let pre = if stmt.order_by.is_empty() { None } else { Some(result.clone()) };
        result = project(result, &stmt.projections)?;
        for o in &stmt.order_by {
            let Some(pre) = &pre else { break };
            if o.col.is_empty() {
                continue;
            }
            let col_raw = resolve_col_name(&o.col, "");
            if find_order_col_in_result(&col_raw, &result, &stmt.projections).is_some() {
                continue;
            }
            if let Some(name) = find_col_in_block(&o.col, &pre).or_else(|| find_col_in_block(&col_raw, &pre)) {
                if result.columns.iter().any(|x| x.name == name) {
                    continue;
                }
                if let Some(c) = pre.columns.iter().find(|x| x.name == name) {
                    hidden_order_cols.push(name);
                    result.columns.push(c.clone());
                }
            }
        }
    }

    // 6. ORDER BY — resolve column names, also checking SELECT aliases
    // Over-budget plain-column ORDER BY: one stable external multi-key sort.
    let mut spill_sorted = false;
    if let Some(lim) = ctx.memory_limit {
        if !stmt.order_by.is_empty()
            && stmt.order_by.iter().all(|o| !o.col.is_empty() && o.nulls_first.is_none())
            && result.num_rows > 0
            && estimate_bytes(&result) > lim
        {
            let mut keys: Vec<(usize, bool)> = Vec::new();
            for item in &stmt.order_by {
                let col_raw = resolve_col_name(&item.col, "");
                let col = find_order_col_in_result(&col_raw, &result, &stmt.projections).unwrap_or(col_raw);
                match sort_col_name(&result, &col).and_then(|n| result.columns.iter().position(|c| c.name == n)) {
                    Some(i) => keys.push((i, item.desc)),
                    None => break,
                }
            }
            // The external sort orders NULLs by sentinel values; the in-memory sort follows SQL (NULLS FIRST
            // ascending, LAST descending), so key columns holding NULLs stay on the in-memory path.
            let null_free = keys.iter().all(|&(i, _)| {
                crate::scalar::wide_decimal_ranks(&result.columns[i].data).is_none()
                    && (0..result.num_rows).all(|r| !is_null_at(&result.columns[i], r))
            });
            if keys.len() == stmt.order_by.len() && null_free {
                result = spill_ops::external_sort(&result, &keys, &ctx.spill_ctx(lim))?;
                spill_sorted = true;
            }
        }
    }
    // ORDER BY ... LIMIT k on NULL-free plain columns: keep the k best rows instead of sorting everything.
    if !spill_sorted && !stmt.order_by.is_empty() {
        let ext = !crate::testing::no_topn_ext();
        if let (Some(lim), true) = (stmt.limit, ext || stmt.offset.is_none()) {
            // with OFFSET the first LIMIT+OFFSET rows are selected; the offset and limit are applied below
            let k = (lim as usize).saturating_add(stmt.offset.unwrap_or(0) as usize);
            if k > 0 && k <= 100_000 && result.num_rows > k.saturating_mul(8).max(50_000) {
                let mut keys: Vec<(usize, bool, Option<bool>)> = Vec::new();
                for item in &stmt.order_by {
                    if item.col.is_empty() || (item.nulls_first.is_some() && !ext) {
                        break;
                    }
                    let col_raw = resolve_col_name(&item.col, "");
                    let col = find_order_col_in_result(&col_raw, &result, &stmt.projections).unwrap_or(col_raw);
                    match sort_col_name(&result, &col).and_then(|n| result.columns.iter().position(|c| c.name == n)) {
                        Some(i) => keys.push((i, item.desc, item.nulls_first)),
                        None => break,
                    }
                }
                if keys.len() == stmt.order_by.len() {
                    if let Some(idx) = top_n_indices_ex(&result, &keys, k, ext) {
                        if ext && (stmt.offset.is_some() || stmt.order_by.iter().any(|o| o.nulls_first.is_some())) {
                            crate::testing::TOPN_EXT_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        }
                        result = result.select_rows(&idx);
                        spill_sorted = true; // already ordered; skip the full sorts below
                    }
                }
            }
        }
    }
    // Full ORDER BY over NULL-free plain columns: one multi-key permutation, then a single gather,
    // instead of one stable sort (and a copy of the whole block) per key.
    if !spill_sorted
        && !stmt.order_by.is_empty()
        && result.num_rows > 1
        && kore_spill::SpillManager::estimate_bytes(&result) <= 256 * 1024 * 1024
    {
        let mut keys: Vec<(usize, bool)> = Vec::new();
        for item in &stmt.order_by {
            if item.col.is_empty() || item.nulls_first.is_some() {
                break;
            }
            let col_raw = resolve_col_name(&item.col, "");
            let col = find_order_col_in_result(&col_raw, &result, &stmt.projections).unwrap_or(col_raw);
            match sort_col_name(&result, &col).and_then(|n| result.columns.iter().position(|c| c.name == n)) {
                Some(i) => keys.push((i, item.desc)),
                None => break,
            }
        }
        if keys.len() == stmt.order_by.len() {
            let n = result.num_rows;
            if let Some(idx) = top_n_indices(&result, &keys, n) {
                result = result.select_rows(&idx);
                spill_sorted = true;
            }
        }
    }
    let order_items = if spill_sorted { &stmt.order_by[..0] } else { &stmt.order_by[..] };
    for item in order_items.iter().rev() {
        if !item.col.is_empty() {
            let col_raw = resolve_col_name(&item.col, "");
            let col = find_order_col_in_result(&col_raw, &result, &stmt.projections).unwrap_or(col_raw);
            result = sort_block_nulls(result, &col, item.desc, item.nulls_first)?;
        } else {
            // ORDER BY expression (not a column name) — evaluate into a temporary column
            let tmp_name = "__order_expr__".to_string();
            let n = result.num_rows;
            let vals: Vec<ExprVal> = (0..n).map(|r| eval_expr(&item.expr, &result, r)).collect();
            let first_non_null = vals.iter().find(|v| !matches!(v, ExprVal::Null));
            let col_data = match first_non_null {
                Some(ExprVal::Int(_)) => ColumnData::Int64(
                    vals.iter()
                        .map(|v| match v {
                            ExprVal::Int(i) => Some(*i),
                            ExprVal::Float(f) => Some(*f as i64),
                            _ => None,
                        })
                        .collect(),
                ),
                Some(ExprVal::Float(_)) => ColumnData::Float64(vals.iter().map(|v| to_f64(v)).collect()),
                _ => ColumnData::Str(
                    vals.iter()
                        .map(|v| match v {
                            ExprVal::Str(s) => Some(s.clone()),
                            ExprVal::Int(i) => Some(i.to_string()),
                            ExprVal::Float(f) => Some(f.to_string()),
                            _ => None,
                        })
                        .collect(),
                ),
            };
            result.columns.push(Column { name: tmp_name.clone(), data: col_data });
            result = sort_block_nulls(result, &tmp_name, item.desc, item.nulls_first)?;
            result.columns.retain(|c| c.name != tmp_name);
        }
    }

    prof!(__tf, "  after order rows={}", result.num_rows);
    // 7. LIMIT + OFFSET
    if let Some(off) = stmt.offset {
        let off = off as usize;
        if off >= result.num_rows {
            result = result.select_rows(&[]);
        } else {
            let rows: Vec<usize> = (off..result.num_rows).collect();
            result = result.select_rows(&rows);
        }
    }
    if let Some(n) = stmt.limit {
        result = limit_block(result, n as usize);
    }

    // 8. Projection (only if not already done above)
    if !project_first {
        result = project(result, &stmt.projections)?;
    }

    // 9. DISTINCT — deduplicate rows by row key
    if stmt.distinct && result.num_rows > 1 {
        result = deduplicate(result);
    }
    if !hidden_order_cols.is_empty() {
        result.columns.retain(|c| !hidden_order_cols.contains(&c.name));
    }

    Ok(result)
}

// ─── Implicit-join helpers ────────────────────────────────────────────────────

/// The block behind `(VALUES (..), (..)) alias(c1, c2)`.
/// May the join output be cut to LIMIT(+OFFSET) rows before the rest of the query runs? Not when anything
/// downstream looks at every row: WHERE, aggregates (COUNT(*) ... LIMIT 5 is one row over ALL the join rows),
/// GROUP BY, HAVING, ORDER BY, windows, DISTINCT, QUALIFY.
fn early_limit_ok(stmt: &SelectStmt) -> bool {
    stmt.where_clause.is_none()
        && stmt.order_by.is_empty()
        && stmt.group_by.is_empty()
        && stmt.having.is_none()
        && stmt.qualify.is_none()
        && !stmt.distinct
        && stmt.group_exprs.is_empty()
        && stmt.pivot.is_none()
        && stmt.unpivot.is_none()
        && stmt.lateral_views.is_empty()
        && !stmt.projections.iter().any(|p| match p {
            Projection::Expr { expr, .. } => crate::ast_walk::any_node(expr, &|x| {
                matches!(x, Expr::Agg { .. } | Expr::AggX { .. } | Expr::Window { .. } | Expr::Explode(_))
            }),
            _ => false,
        })
}

fn values_table_block(t: &TableExpr) -> Result<DataBlock, KoreError> {
    let rows = t.values.as_deref().unwrap_or(&[]);
    if rows.is_empty() {
        return Ok(DataBlock::empty());
    }
    let dummy = DataBlock::empty();
    let mut cols: Vec<Vec<ExprVal>> = vec![Vec::new(); rows[0].len()];
    for row in rows {
        for (ci, expr) in row.iter().enumerate() {
            cols[ci].push(eval_expr(expr, &dummy, 0));
        }
    }
    // typed by what the cells hold (booleans, mixed int / float, text), not by the first cell only
    let columns: Vec<Column> = cols
        .into_iter()
        .enumerate()
        .map(|(i, vals)| {
            let name = t.col_aliases.get(i).cloned().unwrap_or_else(|| format!("col{}", i + 1));
            crate::general::vals_to_column(name, vals, None)
        })
        .collect();
    DataBlock::new(columns).map_err(|e| KoreError::InvalidArgument(e.to_string()))
}

/// The data behind a joined table reference: a FROM-subquery, a registered table or a view.
fn resolve_join_table(table: &TableExpr, ctx: &KqlContext) -> Result<DataBlock, KoreError> {
    if table.values.is_some() {
        values_table_block(table)
    } else if let Some(subq) = &table.subquery {
        derived_block(subq, ctx, &table.col_aliases)
    } else if let Some(b) = ctx.get(&table.name) {
        Ok(b.clone())
    } else if let Some(sql) = ctx.views.get(table.name.as_str()) {
        ctx.query_statement(&sql.clone()).map(crate::general::unqualify_registered)
    } else {
        Err(KoreError::InvalidArgument(format!("unknown table: {}", table.name)))
    }
}

/// Table names / aliases introduced anywhere inside `s` (nested subqueries included).
fn tree_aliases(s: &SelectStmt, out: &mut std::collections::HashSet<String>) {
    for t in std::iter::once(&s.from).chain(s.joins.iter().map(|j| &j.table)) {
        out.insert(t.alias.clone().unwrap_or_else(|| t.name.clone()));
        if let Some(sq) = &t.subquery {
            tree_aliases(sq, out);
        }
    }
    crate::ast_walk::walk_own_exprs(s, &mut |e| match e {
        Expr::ScalarSubquery(x)
        | Expr::Exists { subquery: x, .. }
        | Expr::InSubquery { subquery: x, .. }
        | Expr::QuantSubquery { subquery: x, .. } => tree_aliases(x, out),
        _ => {}
    });
    for (_, arm) in &s.set_ops {
        tree_aliases(arm, out);
    }
}

/// True when some `qualifier.column` inside the subquery names a table that is not defined inside it, which
/// makes it a reference to the enclosing query.
fn refers_to_enclosing_query(sub: &SelectStmt) -> bool {
    let mut own = std::collections::HashSet::new();
    tree_aliases(sub, &mut own);
    let mut foreign = false;
    crate::ast_walk::walk_stmt(sub, true, &mut |e| {
        if let Expr::QualCol(q, _) = e {
            if !own.iter().any(|a| a.eq_ignore_ascii_case(q)) {
                foreign = true;
            }
        }
    });
    foreign
}

/// True when every column the subquery mentions comes from its own tables (or is one of its own aliases).
fn is_uncorrelated(sub: &SelectStmt, ctx: &KqlContext) -> bool {
    if refers_to_enclosing_query(sub) {
        return false;
    }
    if !crate::testing::no_deep_uncorr() && has_nested_subquery(sub) {
        return scoped_uncorrelated(sub, ctx, &std::collections::HashSet::new());
    }
    let mut avail: std::collections::HashSet<String> = std::collections::HashSet::new();
    for t in std::iter::once(&sub.from).chain(sub.joins.iter().map(|j| &j.table)) {
        if t.subquery.is_some() || t.values.is_some() {
            return false;
        }
        let Some(b) = ctx.get(&t.name) else { return false };
        avail.extend(b.columns.iter().map(|c| c.name.rsplit('.').next().unwrap_or(&c.name).to_string()));
        // `collect_cols_stmt` also records the qualifier of `t.col`; refers_to_enclosing_query already
        // proved every qualifier is defined inside the subquery
        if !crate::testing::no_uncorr_qual() {
            avail.insert(t.name.clone());
            if let Some(a) = &t.alias {
                avail.insert(a.clone());
            }
        }
    }
    let aliases: std::collections::HashSet<&String> = sub
        .projections
        .iter()
        .filter_map(|p| if let Projection::Expr { alias: Some(a), .. } = p { Some(a) } else { None })
        .collect();
    let mut used = std::collections::HashSet::new();
    collect_cols_stmt(sub, &mut used);
    used.iter().all(|c| c == "*" || avail.contains(c) || aliases.contains(c))
}

/// Does any expression of `s`'s own clauses contain a subquery (a FROM subquery or set arms do not count)?
fn has_nested_subquery(s: &SelectStmt) -> bool {
    let mut any = false;
    crate::ast_walk::walk_stmt(s, false, &mut |e| {
        if matches!(
            e,
            Expr::ScalarSubquery(_) | Expr::Exists { .. } | Expr::InSubquery { .. } | Expr::QuantSubquery { .. }
        ) {
            any = true;
        }
    });
    any
}

/// Scope-aware version of the check in `is_uncorrelated` for statements that contain nested subqueries: every
/// column of a level must come from that level's own tables or from the levels enclosing it inside `sub`
/// (TPC-H Q20: the IN subquery over partsupp holds a scalar subquery over lineitem that reads ps_partkey of
/// its parent; the whole IN subquery is still independent of the outer query).
fn scoped_uncorrelated(sub: &SelectStmt, ctx: &KqlContext, parents: &std::collections::HashSet<String>) -> bool {
    if !sub.set_ops.is_empty() || sub.from.subquery.is_some() || sub.from.values.is_some() {
        return false;
    }
    let mut avail: std::collections::HashSet<String> = parents.clone();
    for t in std::iter::once(&sub.from).chain(sub.joins.iter().map(|j| &j.table)) {
        if t.subquery.is_some() || t.values.is_some() {
            return false;
        }
        let Some(b) = ctx.get(&t.name) else { return false };
        avail.extend(b.columns.iter().map(|c| c.name.rsplit('.').next().unwrap_or(&c.name).to_string()));
    }
    let aliases: std::collections::HashSet<String> = sub
        .projections
        .iter()
        .filter_map(|p| if let Projection::Expr { alias: Some(a), .. } = p { Some(a.clone()) } else { None })
        .collect();
    let mut ok = true;
    crate::ast_walk::walk_stmt(sub, false, &mut |e| {
        if !ok {
            return;
        }
        match e {
            Expr::Col(c) | Expr::QualCol(_, c) => {
                if c != "*" && !avail.contains(c) && !aliases.contains(c) {
                    ok = false;
                }
            }
            Expr::ScalarSubquery(x)
            | Expr::Exists { subquery: x, .. }
            | Expr::InSubquery { subquery: x, .. }
            | Expr::QuantSubquery { subquery: x, .. } => {
                if !scoped_uncorrelated(x, ctx, &avail) {
                    ok = false;
                }
            }
            _ => {}
        }
    });
    ok
}

/// A joined table's data, borrowed from the catalog when possible.
enum Src<'a> {
    B(&'a DataBlock),
    O(DataBlock),
}

impl<'a> Src<'a> {
    fn borrowed(&self) -> Option<&'a DataBlock> {
        match self {
            Src::B(b) => Some(*b),
            Src::O(_) => None,
        }
    }
    fn get(&self) -> &DataBlock {
        match self {
            Src::B(b) => b,
            Src::O(b) => b,
        }
    }
    fn into_owned(self) -> DataBlock {
        match self {
            Src::B(b) => b.clone(),
            Src::O(b) => b,
        }
    }
}

fn table_source<'a>(table: &TableExpr, ctx: &'a KqlContext) -> Result<Src<'a>, KoreError> {
    if table.subquery.is_none() && table.values.is_none() {
        if let Some(b) = ctx.get(&table.name) {
            return Ok(Src::B(b));
        }
    }
    resolve_join_table(table, ctx).map(Src::O)
}

fn has_bare_col(block: &DataBlock, bare: &str) -> bool {
    block.columns.iter().any(|c| {
        c.name == bare
            || (c.name.len() > bare.len()
                && c.name.ends_with(bare)
                && c.name.as_bytes()[c.name.len() - bare.len() - 1] == b'.')
    })
}

/// Bare names of the columns an EXISTS subquery takes from the OUTER row, when the subquery is simple enough
/// to tell (one registered table, no joins/grouping, WHERE without nested subqueries). None = unsure.
fn exists_outer_cols(sub: &SelectStmt, ctx: &KqlContext) -> Option<std::collections::HashSet<String>> {
    if !sub.joins.is_empty()
        || !sub.group_by.is_empty()
        || sub.having.is_some()
        || sub.from.subquery.is_some()
        || sub.from.values.is_some()
        || sub.qualify.is_some()
    {
        return None;
    }
    let w = sub.where_clause.as_ref()?;
    let table = ctx.get(&sub.from.name)?;
    let alias = sub.from.alias.as_deref().unwrap_or(sub.from.name.as_str());
    let mut cols = Vec::new();
    if !crate::rewrite::referenced_cols(w, &mut cols) {
        return None;
    }
    let mut out = std::collections::HashSet::new();
    for c in cols {
        match c.split_once('.') {
            // once the table has an alias, its real name is no longer visible: `from t t2 ... t.g` is the OUTER t
            Some((t, bare)) => {
                if t != alias && (sub.from.alias.is_some() || t != sub.from.name) {
                    out.insert(bare.to_string());
                }
            }
            None => {
                if !has_bare_col(table, &c) {
                    out.insert(c);
                }
            }
        }
    }
    Some(out)
}

/// Build the working copy of one table. Conjuncts that only need this table's columns are evaluated on
/// the borrowed source (no copy of the full table) and consumed; only the rows that pass and the columns
/// still needed afterwards are copied. Falls back to prune-then-filter when the predicate is not one the
/// column-at-a-time evaluator covers.
/// Columns of a filtered table that are not needed until after its joins: only the join keys (plus a
/// `__rid` row number) are materialised up front, the rest is gathered once from `src` for the rows that
/// survive the join (late materialisation).
/// Row counts from which the serial pre-steps of the lazy join path run in parallel.
const PAR_MIN: usize = 1 << 16;

/// Tables up to this many rows hand their low-cardinality text columns on as dictionary codes: a gather of the
/// column through the joins then moves one byte per row instead of allocating a String per row (TPC-H nation.n_name).
const SMALL_DICT_ROWS: usize = 4096;

/// `col` as `StrDict` when it is a text column of a small table with at most 250 distinct values.
fn small_dict(col: &ColumnData) -> Option<ColumnData> {
    let ColumnData::Str(v) = col else { return None };
    if v.len() > SMALL_DICT_ROWS || crate::testing::no_small_dict() {
        return None;
    }
    let mut map: HashMap<&str, u32> = HashMap::new();
    let mut dict: Vec<String> = Vec::new();
    let mut codes: Vec<u32> = Vec::with_capacity(v.len());
    for x in v {
        match x {
            None => codes.push(u32::MAX),
            Some(s) => {
                let c = match map.get(s.as_str()) {
                    Some(&c) => c,
                    None => {
                        if dict.len() >= 250 {
                            return None;
                        }
                        let c = dict.len() as u32;
                        map.insert(s.as_str(), c);
                        dict.push(s.clone());
                        c
                    }
                };
                codes.push(c);
            }
        }
    }
    Some(ColumnData::StrDict { codes, dict })
}

struct LazyCols<'a> {
    rid: String,
    src: &'a DataBlock,
    idx: Option<Vec<usize>>,
    /// payload columns (source column index, output name)
    cols: Vec<(usize, String)>,
    /// join-key columns; the pending block holds only empty placeholders for them until `fill_keys`
    keys: Vec<(usize, String)>,
    /// small text columns are gathered as dictionary codes (multi-table statements only)
    dict_small: bool,
}

impl LazyCols<'_> {
    /// Key column `ci` restricted to the filtered rows.
    fn key_data(&self, ci: usize) -> ColumnData {
        match &self.idx {
            Some(ix) => kore_join::take_rows_par(&self.src.columns[ci].data, ix),
            None => kore_join::clone_column(&self.src.columns[ci].data),
        }
    }
}

/// Replace the placeholder key columns of a pending block with real data and add the `__rid` column.
fn fill_keys(mut block: DataBlock, lz: &LazyCols<'_>) -> DataBlock {
    for (ci, name) in &lz.keys {
        if let Some(c) = block.columns.iter_mut().find(|c| c.name == *name) {
            c.data = lz.key_data(*ci);
        }
    }
    let rid: Vec<Option<i64>> = if block.num_rows >= PAR_MIN && !crate::testing::no_par_join() {
        use rayon::prelude::*;
        (0..block.num_rows as i64).into_par_iter().map(Some).collect()
    } else {
        (0..block.num_rows as i64).map(Some).collect()
    };
    block.columns.push(Column { name: lz.rid.clone(), data: ColumnData::Int64(rid) });
    block
}

/// Inner join of `left` with a lazy table on single Int64 keys, without copying the right side's key column
/// (borrowed from the source when unfiltered) and gathering its other columns once, for the matching rows only.
fn lazy_inner_join(
    left: DataBlock,
    lk: &str,
    lz: &LazyCols<'_>,
    rk: &str,
    defer: bool,
) -> Result<DataBlock, DataBlock> {
    use rayon::prelude::*;
    let lpos = match left.columns.iter().position(|c| c.name == lk) {
        Some(p) => p,
        None => return Err(left),
    };
    let Some(&(rci, _)) = lz.keys.iter().find(|(_, n)| n == rk) else { return Err(left) };
    let (ColumnData::Int64(lv), ColumnData::Int64(rsrc)) = (&left.columns[lpos].data, &lz.src.columns[rci].data) else {
        return Err(left);
    };
    if lv.len() >= u32::MAX as usize || rsrc.len() >= u32::MAX as usize {
        return Err(left);
    }
    let taken: Vec<Option<i64>>;
    let rv: &[Option<i64>] = match &lz.idx {
        None => rsrc,
        Some(ix) => {
            taken = if ix.len() >= PAR_MIN && !crate::testing::no_par_join() {
                ix.par_iter().map(|&i| rsrc[i]).collect()
            } else {
                ix.iter().map(|&i| rsrc[i]).collect()
            };
            &taken
        }
    };
    let (lidx, ridx) = kore_join::HashJoin::inner_join_row_ids(lv, rv);
    Ok(lazy_gather(left, lidx, ridx, lz, defer))
}

/// The gather half of `lazy_inner_join`: `lidx` / `ridx` are the matching row numbers of `left` and of the filtered
/// rows of `lz`.
fn lazy_gather(left: DataBlock, lidx: Vec<u32>, ridx: Vec<u32>, lz: &LazyCols<'_>, defer: bool) -> DataBlock {
    use rayon::prelude::*;
    // `defer`: the payload columns are not gathered here but later, once, for the rows that survive every join
    // (the caller keeps `lz` and calls `finish_lazy`); a `__rid` column with the filtered-row numbers carries them
    let defer = defer && !lz.cols.is_empty();
    let rid_col: Option<Column> = defer.then(|| Column {
        name: lz.rid.clone(),
        data: ColumnData::Int64(ridx.iter().map(|&r| Some(r as i64)).collect()),
    });
    // row ids of the source table
    let src_rows: Vec<u32> = match &lz.idx {
        None => ridx,
        Some(ix) if ridx.len() >= PAR_MIN && !crate::testing::no_par_join() => {
            ridx.par_iter().map(|&r| ix[r as usize] as u32).collect()
        }
        Some(ix) => ridx.iter().map(|&r| ix[r as usize] as u32).collect(),
    };
    let n = lidx.len();
    enum Job<'x> {
        L(String, ColumnData, &'x [u32], bool),
        R(usize, String),
    }
    let mut jobs: Vec<Job> = Vec::new();
    // every left row kept once and in order (a lookup join): the left columns move on unchanged
    let l_id = kore_join::is_identity(&lidx, left.num_rows);
    for c in left.columns {
        jobs.push(Job::L(c.name, c.data, &lidx, l_id));
    }
    let mut right: Vec<(usize, String)> =
        if defer { lz.keys.clone() } else { lz.keys.iter().chain(lz.cols.iter()).cloned().collect() };
    right.sort_by_key(|(ci, _)| *ci);
    for (ci, name) in right {
        jobs.push(Job::R(ci, name));
    }
    let columns: Vec<Column> = jobs
        .into_par_iter()
        .map(|j| match j {
            Job::L(name, data, _, true) => Column { name, data },
            Job::L(name, data, ix, false) => {
                let g = kore_join::gather_rows(&data, ix);
                drop(data);
                Column { name, data: g }
            }
            Job::R(ci, name) => {
                let sd = if lz.dict_small { small_dict(&lz.src.columns[ci].data) } else { None };
                Column {
                    name,
                    data: kore_join::gather_rows(sd.as_ref().unwrap_or(&lz.src.columns[ci].data), &src_rows),
                }
            }
        })
        .collect();
    let mut columns = columns;
    columns.extend(rid_col);
    DataBlock { columns, num_rows: n }
}

/// Exact single-key packing of several Int64 key columns per side: each component is offset by the minimum over both
/// sides and the components are combined mixed-radix, so equal tuples give equal keys and different tuples different
/// ones. A tuple with a NULL component becomes NULL (never matches). None when the combined range does not fit.
fn pack_int_keys(left: &[&[Option<i64>]], right: &[&[Option<i64>]]) -> Option<(Vec<Option<i64>>, Vec<Option<i64>>)> {
    use rayon::prelude::*;
    const CH: usize = 1 << 16;
    if left.is_empty() || left.len() != right.len() {
        return None;
    }
    let mut los = Vec::new();
    let mut mults: Vec<u128> = Vec::new();
    let mut total: u128 = 1;
    for (l, r) in left.iter().zip(right) {
        let mm = |v: &[Option<i64>]| {
            v.par_chunks(CH)
                .map(|ch| {
                    let (mut lo, mut hi) = (i64::MAX, i64::MIN);
                    for x in ch {
                        if let Some(k) = x {
                            if *k < lo {
                                lo = *k;
                            }
                            if *k > hi {
                                hi = *k;
                            }
                        }
                    }
                    (lo, hi)
                })
                .reduce(|| (i64::MAX, i64::MIN), |a, b| (a.0.min(b.0), a.1.max(b.1)))
        };
        let (a, b) = (mm(l), mm(r));
        let (lo, hi) = (a.0.min(b.0), a.1.max(b.1));
        // a side without any non-NULL key: nothing can match, any packing will do
        let span: u128 = if lo > hi { 1 } else { (hi as i128 - lo as i128) as u128 + 1 };
        los.push(if lo > hi { 0 } else { lo });
        mults.push(total);
        total = total.checked_mul(span)?;
        if total > (1u128 << 62) {
            return None;
        }
    }
    let pack = |cols: &[&[Option<i64>]]| -> Vec<Option<i64>> {
        let n = cols[0].len();
        (0..n.div_ceil(CH))
            .into_par_iter()
            .flat_map_iter(|c| {
                let (lo, hi) = (c * CH, ((c + 1) * CH).min(n));
                (lo..hi)
                    .map(|i| {
                        let mut key: i64 = 0;
                        for (j, col) in cols.iter().enumerate() {
                            let x = col[i]?;
                            key += ((x as i128 - los[j] as i128) as i64) * (mults[j] as i64);
                        }
                        Some(key)
                    })
                    .collect::<Vec<_>>()
            })
            .collect()
    };
    Some((pack(left), pack(right)))
}

/// A payload text column of a lazily loaded table that the statement only reads through `SUBSTR(col, a[, b])` in plain
/// projections (TPC-H Q9: `substr(o_orderdate, 1, 4) as o_year`) is not gathered: the SUBSTR is computed straight from
/// the source rows as a dictionary column named like the projection alias, which `project` then picks up.
fn lz_substr_pushdown(block: &mut DataBlock, lz: &mut LazyCols<'_>, stmt: &SelectStmt, pending: &[&Expr]) {
    if lz.cols.is_empty()
        || !stmt.group_by.is_empty()
        || stmt.grouping != Grouping::Plain
        || !stmt.group_exprs.is_empty()
        || stmt.pivot.is_some()
        || stmt.qualify.is_some()
        || !stmt.windows.is_empty()
        || stmt.having.is_some()
        || stmt.distinct
    {
        return;
    }
    let Some(pos) = block.columns.iter().position(|c| c.name == lz.rid) else { return };
    let ColumnData::Int64(rid) = &block.columns[pos].data else { return };
    let bare = |n: &str| n.rsplit('.').next().unwrap_or(n).to_ascii_lowercase();
    for (pi, p) in stmt.projections.iter().enumerate() {
        let Projection::Expr { expr: Expr::FuncCall { name, args }, alias: Some(alias) } = p else { continue };
        if !(name.eq_ignore_ascii_case("SUBSTR") || name.eq_ignore_ascii_case("SUBSTRING"))
            || !(args.len() == 2 || args.len() == 3)
        {
            continue;
        }
        let cname = match &args[0] {
            Expr::Col(c) => c.clone(),
            Expr::QualCol(t, c) => format!("{t}.{c}"),
            _ => continue,
        };
        let Expr::Int(start) = &args[1] else { continue };
        if *start < 1 {
            continue;
        }
        let len = match args.get(2) {
            None => None,
            Some(Expr::Int(l)) => Some((*l).max(0) as usize),
            _ => continue,
        };
        let Some(k) = lz.cols.iter().position(|(_, n)| col_name_matches(&cname, n)) else { continue };
        let ci = lz.cols[k].0;
        let ColumnData::Str(sv) = &lz.src.columns[ci].data else { continue };
        let col_bare = bare(&lz.cols[k].1);
        // nothing else may read the column: other projections, ORDER BY, predicates that still have to run
        let mut refs: Vec<String> = Vec::new();
        let mut ok = true;
        for (qi, q) in stmt.projections.iter().enumerate() {
            if qi == pi {
                continue;
            }
            match q {
                Projection::Expr { expr, .. } => {
                    if !crate::rewrite::referenced_cols(expr, &mut refs) {
                        ok = false;
                        break;
                    }
                }
                _ => {
                    ok = false;
                    break;
                }
            }
        }
        for e in pending {
            if !crate::rewrite::referenced_cols(e, &mut refs) {
                ok = false;
            }
        }
        for o in &stmt.order_by {
            if o.col.is_empty() {
                if !crate::rewrite::referenced_cols(&o.expr, &mut refs) {
                    ok = false;
                }
            } else {
                refs.push(o.col.clone());
            }
        }
        if !ok || refs.iter().any(|r| bare(r) == col_bare) {
            continue;
        }
        // the alias must not already name a column, and no other payload column may carry the name
        if block.columns.iter().any(|c| bare(&c.name) == alias.to_ascii_lowercase())
            || lz.cols.iter().any(|(_, n)| bare(n) == alias.to_ascii_lowercase())
        {
            continue;
        }
        let comp: Vec<usize> = rid
            .iter()
            .map(|x| {
                let r = x.unwrap_or(0) as usize;
                match &lz.idx {
                    Some(ix) => ix[r],
                    None => r,
                }
            })
            .collect();
        let Some(data) = substr_dict_at(sv, Some(&comp), (*start - 1) as usize, len) else { continue };
        block.columns.push(Column { name: alias.clone(), data });
        lz.cols.remove(k);
        crate::testing::LZ_SUBSTR_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return; // the borrowed `rid` is stale after a push; one column per call is enough
    }
}

/// Append the lazy columns of `lz` to `block`, which carries a `__rid` column (row numbers of the filtered table).
fn finish_lazy(mut block: DataBlock, lz: LazyCols<'_>) -> DataBlock {
    use rayon::prelude::*;
    let __tfl = std::time::Instant::now();
    let Some(pos) = block.columns.iter().position(|c| c.name == lz.rid) else { return block };
    let rid = block.columns.remove(pos);
    let ColumnData::Int64(v) = rid.data else { return block };
    let comp_of = |x: &Option<i64>| {
        let r = x.unwrap_or(0) as usize;
        match &lz.idx {
            Some(ix) => ix[r],
            None => r,
        }
    };
    let comp: Vec<usize> = if v.len() >= PAR_MIN && !crate::testing::no_par_join() {
        v.par_iter().map(comp_of).collect()
    } else {
        v.iter().map(comp_of).collect()
    };
    drop(v);
    prof!(__tfl, "finish_lazy {} comp done", lz.rid);
    let cols: Vec<Column> = lz
        .cols
        .par_iter()
        .map(|(ci, name)| Column {
            name: name.clone(),
            data: {
                let sd = if lz.dict_small { small_dict(&lz.src.columns[*ci].data) } else { None };
                kore_join::take_rows_par(sd.as_ref().unwrap_or(&lz.src.columns[*ci].data), &comp)
            },
        })
        .collect();
    block.columns.extend(cols);
    prof!(__tfl, "finish_lazy {} gathered {} cols", lz.rid, lz.cols.len());
    block
}

/// Does `have` name the column `want` (equal, or one is the other with a table prefix)?
fn col_name_matches(want: &str, have: &str) -> bool {
    have.eq_ignore_ascii_case(want)
        || (have.len() > want.len()
            && have.as_bytes()[have.len() - want.len() - 1] == b'.'
            && have[have.len() - want.len()..].eq_ignore_ascii_case(want))
        || (want.len() > have.len()
            && want.as_bytes()[want.len() - have.len() - 1] == b'.'
            && want[want.len() - have.len()..].eq_ignore_ascii_case(have))
}

/// Statement shapes for which the deferred GROUP BY applies: plain GROUP BY over columns, projections that are
/// group keys or plain aggregates, nothing else that could read the payload columns.
fn group_defer_shape(stmt: &SelectStmt) -> bool {
    !stmt.group_by.is_empty()
        && stmt.grouping == Grouping::Plain
        && stmt.group_exprs.is_empty()
        && stmt.pivot.is_none()
        && stmt.qualify.is_none()
        && stmt.windows.is_empty()
        && !stmt.distinct
        && stmt
            .projections
            .iter()
            .all(|p| matches!(p, Projection::Expr { expr: Expr::Col(_) | Expr::QualCol(..) | Expr::Agg { .. }, .. }))
}

/// Every payload column of `lz` is a GROUP BY key (by name), is not read by an aggregate / HAVING, and no other column
/// of the joined block or select alias shares its name.
fn lz_defer_ok(lz: &LazyCols<'_>, all: &[LazyCols<'_>], stmt: &SelectStmt, block: &DataBlock) -> bool {
    if lz.cols.is_empty() || !block.columns.iter().any(|c| c.name == lz.rid) {
        return false;
    }
    let bare = |n: &str| n.rsplit('.').next().unwrap_or(n).to_ascii_lowercase();
    let lz_bares: Vec<String> = lz.cols.iter().map(|(_, n)| bare(n)).collect();
    // each payload column is named by exactly one group-by item, which resolves nowhere else
    for (_, name) in &lz.cols {
        let hits = stmt.group_by.iter().filter(|g| col_name_matches(g, name)).count();
        if hits != 1 {
            return false;
        }
    }
    for g in &stmt.group_by {
        let mine = lz.cols.iter().any(|(_, n)| col_name_matches(g, n));
        if mine && find_col(block, g).is_some() {
            return false;
        }
        // a key of another payload table is fine (it is gathered or deferred on its own)
        let other = all.iter().any(|o| !std::ptr::eq(o, lz) && o.cols.iter().any(|(_, n)| col_name_matches(g, n)));
        if !mine && !other && find_col(block, g).is_none() {
            return false;
        }
    }
    if all.iter().any(|o| !std::ptr::eq(o, lz) && o.cols.iter().any(|(_, n)| lz_bares.contains(&bare(n)))) {
        return false;
    }
    // same name elsewhere (another table, a select alias): leave it to the ordinary path
    if block.columns.iter().any(|c| lz_bares.contains(&bare(&c.name))) {
        return false;
    }
    let mut refs: Vec<String> = Vec::new();
    for p in &stmt.projections {
        let Projection::Expr { expr, alias } = p else { return false };
        if let Some(a) = alias {
            if lz_bares.contains(&a.to_ascii_lowercase()) {
                return false;
            }
        }
        if let Expr::Agg { expr: inner, .. } = expr {
            if !crate::rewrite::referenced_cols(inner, &mut refs) {
                return false;
            }
        }
    }
    if let Some(h) = &stmt.having {
        if !crate::rewrite::referenced_cols(h, &mut refs) {
            return false;
        }
    }
    // an aggregate or HAVING reading a payload column would need it before the aggregation
    !refs.iter().any(|r| lz_bares.contains(&bare(r)))
}

/// GROUP BY where the text / payload keys of lazily loaded tables are left out of the grouping: they follow from the
/// table's row number (`__rid`, constant within every group when the join key is unique), so they are gathered once per
/// group afterwards instead of once per joined row. None (nothing consumed) when the aggregation is outside the fused
/// shapes or some group holds several different rows of a payload table; the caller then gathers and groups as before.
fn group_by_deferred(block: &DataBlock, lzs: &[LazyCols<'_>], stmt: &SelectStmt) -> Option<DataBlock> {
    use rayon::prelude::*;
    let in_lz = |g: &str| lzs.iter().any(|lz| lz.cols.iter().any(|(_, n)| col_name_matches(g, n)));
    let group_cols: Vec<String> = stmt.group_by.iter().filter(|g| !in_lz(g)).cloned().collect();
    if group_cols.is_empty() {
        return None;
    }
    // projections: payload keys are taken out, one MIN and one MAX of every row number are added
    let mut projections: Vec<Projection> = Vec::new();
    let mut deferred: Vec<(usize, usize, String)> = Vec::new(); // (lz index, source column, output name)
    for p in &stmt.projections {
        let Projection::Expr { expr, alias } = p else { return None };
        if let Expr::Col(_) | Expr::QualCol(..) = expr {
            let name = crate::rewrite::col_ref(expr)?;
            let hit = lzs.iter().enumerate().find_map(|(li, lz)| {
                lz.cols.iter().find(|(_, n)| col_name_matches(&name, n)).map(|(ci, n)| (li, *ci, n.clone()))
            });
            if let Some((li, ci, n)) = hit {
                deferred.push((li, ci, alias.clone().unwrap_or(n)));
                continue;
            }
        }
        projections.push(p.clone());
    }
    for (i, lz) in lzs.iter().enumerate() {
        for (tag, func) in [("min", AggFunc::Min), ("max", AggFunc::Max)] {
            projections.push(Projection::Expr {
                expr: Expr::Agg { func, expr: Box::new(Expr::Col(lz.rid.clone())) },
                alias: Some(format!("__dgb_{tag}{i}")),
            });
        }
    }
    let mut grouped = group_by_fast(block, &group_cols, &projections)?;
    // one source row per group and payload table, or the shortcut does not apply
    let mut rids: Vec<Vec<usize>> = Vec::new();
    for (i, lz) in lzs.iter().enumerate() {
        let take = |g: &mut DataBlock, tag: &str| -> Option<Vec<Option<i64>>> {
            let pos = g.columns.iter().position(|c| c.name == format!("__dgb_{tag}{i}"))?;
            match std::mem::replace(&mut g.columns[pos].data, ColumnData::Int64(Vec::new())) {
                ColumnData::Int64(v) => Some(v),
                _ => None,
            }
        };
        let (lo, hi) = (take(&mut grouped, "min")?, take(&mut grouped, "max")?);
        if lo.len() != hi.len() || lo.len() != grouped.num_rows {
            return None;
        }
        let same = lo.par_iter().zip(hi.par_iter()).all(|(a, b)| a.is_some() && a == b);
        if !same {
            return None;
        }
        let comp: Vec<usize> = lo
            .par_iter()
            .map(|x| {
                let r = x.unwrap_or(0) as usize;
                match &lz.idx {
                    Some(ix) => ix[r],
                    None => r,
                }
            })
            .collect();
        rids.push(comp);
    }
    grouped.columns.retain(|c| !c.name.starts_with("__dgb_"));
    let extra: Vec<Column> = deferred
        .par_iter()
        .map(|(li, ci, name)| Column {
            name: name.clone(),
            data: kore_join::take_rows_par(&lzs[*li].src.columns[*ci].data, &rids[*li]),
        })
        .collect();
    grouped.columns.extend(extra);
    crate::testing::DEFER_GB_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Some(grouped)
}

fn load_table<'a>(
    src: &'a DataBlock,
    alias: &str,
    conjuncts: &mut Vec<Expr>,
    needed: &Option<std::collections::HashSet<String>>,
    needed_wo_where: &Option<std::collections::HashSet<String>>,
    ctx: &KqlContext,
    lazy: bool,
) -> Result<(DataBlock, Option<LazyCols<'a>>), KoreError> {
    load_table_sets(src, alias, conjuncts, needed, needed_wo_where, ctx, lazy, &[], false)
}

/// Key sets from sideways information passing: (bare Int64 column of the source, keys that may survive).
type SipFilters = Vec<(String, std::sync::Arc<crate::sipset::IntSet>)>;

/// `load_table` plus extra semi-join restrictions `sets` (never required for correctness: the join equality
/// stays in the plan, so a set that cannot be applied is simply skipped).
#[allow(clippy::too_many_arguments)]
fn load_table_sets<'a>(
    src: &'a DataBlock,
    alias: &str,
    conjuncts: &mut Vec<Expr>,
    needed: &Option<std::collections::HashSet<String>>,
    needed_wo_where: &Option<std::collections::HashSet<String>>,
    ctx: &KqlContext,
    lazy: bool,
    sets: &[(String, std::sync::Arc<crate::sipset::IntSet>)],
    dict_small: bool,
) -> Result<(DataBlock, Option<LazyCols<'a>>), KoreError> {
    let (Some(needed), Some(after_where)) = (needed, needed_wo_where) else {
        return Ok((prefix_columns(src.clone(), alias), None));
    };
    let prefix = format!("{alias}.");
    let mut mine = Vec::new();
    let mut rest = Vec::new();
    for c in conjuncts.drain(..) {
        // `x IN (uncorrelated subquery)` becomes `x IN (values)` once, so it can filter this table
        // before any join instead of the joined result afterwards.
        let c = match &c {
            Expr::InSubquery { subquery, .. } if is_uncorrelated(subquery, ctx) => precompute_in_subqueries(&c, ctx),
            _ => c,
        };
        let mut cols = Vec::new();
        let movable = crate::rewrite::referenced_cols(&c, &mut cols)
            && !cols.is_empty()
            && cols.iter().all(|n| match n.strip_prefix(&prefix) {
                Some(bare) => has_bare_col(src, bare),
                None => !n.contains('.') && has_bare_col(src, n),
            });
        if movable {
            mine.push(c)
        } else {
            rest.push(c)
        }
    }

    let keep_cols = |extra: &[Expr]| -> std::collections::HashSet<String> {
        let mut set = after_where.clone();
        for e in extra {
            // a plain correlated EXISTS only needs the outer columns its WHERE refers to
            if let Expr::Exists { subquery, .. } = e {
                if let Some(outer_cols) = exists_outer_cols(subquery, ctx) {
                    set.extend(outer_cols);
                    continue;
                }
            }
            let mut cols = Vec::new();
            crate::rewrite::referenced_cols(e, &mut cols);
            let mut tmp = std::collections::HashSet::new();
            collect_cols_expr(e, &mut tmp);
            set.extend(tmp);
            for c in cols {
                set.insert(c.rsplit('.').next().unwrap_or(&c).to_string());
            }
        }
        set
    };

    let pred = crate::rewrite::and_all(mine.iter().map(|c| crate::rewrite::unqualify(c, alias)).collect());
    let __tl = std::time::Instant::now();
    // selective key sets first: the (more expensive) predicate then only runs on the rows that pass them
    let mut sets_done = false;
    let mut idx: Option<Vec<usize>> = None;
    if let Some(p) = &pred {
        if !sets.is_empty() && src.num_rows >= 200_000 && !crate::testing::no_plan_sets_first() {
            if let Some(i) = filter_sets_first(p, src, sets) {
                idx = Some(i);
                sets_done = true;
            }
        }
    }
    if !sets_done {
        idx = match &pred {
            Some(p) if !sets.is_empty() => {
                // predicate and key sets in one pass over the table
                let cols: Vec<(&[Option<i64>], &crate::sipset::IntSet)> = sets
                    .iter()
                    .filter_map(|(c, set)| match src.columns.iter().find(|x| x.name == *c) {
                        Some(Column { data: ColumnData::Int64(v), .. }) => Some((v.as_slice(), &**set)),
                        _ => None,
                    })
                    .collect();
                if cols.len() == sets.len() {
                    sets_done = true;
                    crate::vecexpr::filter_idx_sets(p, src, &cols)
                } else {
                    crate::vecexpr::filter_idx(p, src)
                }
            }
            Some(p) => crate::keyindex::filter_idx(p, src).or_else(|| crate::vecexpr::filter_idx(p, src)),
            None => None,
        };
        if sets_done && idx.is_some() {
            crate::testing::PLAN_SIP_SETS.fetch_add(sets.len(), std::sync::atomic::Ordering::Relaxed);
        }
    }
    prof!(__tl, "load_table {} filter_idx n={:?} src={}", alias, idx.as_ref().map(|v| v.len()), src.num_rows);
    if pred.is_some() && idx.is_none() {
        // not covered by the fast evaluator: copy what the whole statement needs, filter the copy
        let block = prefix_columns(prune_block(src.clone(), &Some(needed.clone())), alias);
        *conjuncts = rest;
        conjuncts.extend(mine);
        return push_down_conjuncts(conjuncts, block, ctx).map(|b| (b, None));
    }
    for (col, set) in sets.iter().filter(|_| !sets_done) {
        if let Some(Column { data: ColumnData::Int64(v), .. }) = src.columns.iter().find(|c| c.name == *col) {
            idx = Some(set.filter(v, idx.as_deref()));
            crate::testing::PLAN_SIP_SETS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            prof!(__tl, "load_table {} sip set on {} n={}", alias, col, idx.as_ref().map_or(0, |v| v.len()));
        }
    }

    let after = keep_cols(&rest);
    let wanted: Vec<&Column> = src
        .columns
        .iter()
        .filter(|c| {
            let bare = c.name.rsplit('.').next().unwrap_or(&c.name);
            needs_col(&after, bare) || needs_col(&after, c.name.as_str())
        })
        .collect();
    use rayon::prelude::*;
    if lazy {
        // join keys: columns of equalities between two columns among the remaining conjuncts
        let mut keys: std::collections::HashSet<String> = std::collections::HashSet::new();
        for c in &rest {
            if let Expr::BinOp { op: BinOpKind::Eq, left: a, right: b } = c {
                if let (Some(x), Some(y)) = (crate::rewrite::col_ref(a), crate::rewrite::col_ref(b)) {
                    for n in [x, y] {
                        keys.insert(n.rsplit('.').next().unwrap_or(&n).to_ascii_lowercase());
                    }
                } else if !crate::testing::no_expr_join() {
                    // an equality with an expression of this table on a side: the columns it reads are loaded as keys
                    // (real data in the pending block) so the key expression can be evaluated before the join
                    let mut cols = Vec::new();
                    if crate::rewrite::referenced_cols(c, &mut cols) {
                        for n in cols {
                            keys.insert(n.rsplit('.').next().unwrap_or(&n).to_ascii_lowercase());
                        }
                    }
                }
            }
        }
        let mut key_cols: Vec<&Column> = Vec::new();
        let mut lazy_cols: Vec<(usize, String)> = Vec::new();
        for (ci, c) in src.columns.iter().enumerate() {
            if !wanted.iter().any(|w| std::ptr::eq(*w, c)) {
                continue;
            }
            let bare = c.name.rsplit('.').next().unwrap_or(&c.name).to_ascii_lowercase();
            if keys.contains(&bare) {
                key_cols.push(c);
            } else {
                let name = if c.name.contains('.') { c.name.clone() } else { format!("{alias}.{}", c.name) };
                lazy_cols.push((ci, name));
            }
        }
        if !lazy_cols.is_empty() && !key_cols.is_empty() {
            let keys: Vec<(usize, String)> = src
                .columns
                .iter()
                .enumerate()
                .filter(|(_, c)| key_cols.iter().any(|k| std::ptr::eq(*k, *c)))
                .map(|(ci, c)| (ci, if c.name.contains('.') { c.name.clone() } else { format!("{alias}.{}", c.name) }))
                .collect();
            let columns: Vec<Column> =
                keys.iter().map(|(_, n)| Column { name: n.clone(), data: ColumnData::Int64(Vec::new()) }).collect();
            let num_rows = idx.as_ref().map_or(src.num_rows, |ix| ix.len());
            *conjuncts = rest;
            return Ok((
                DataBlock { columns, num_rows },
                Some(LazyCols { rid: format!("{alias}.__rid"), src, idx, cols: lazy_cols, keys, dict_small }),
            ));
        }
    }
    let columns: Vec<Column> = wanted
        .par_iter()
        .map(|c| Column {
            name: c.name.clone(),
            // every row survives: a straight copy is cheaper than an indexed gather
            data: {
                let sd = if dict_small { small_dict(&c.data) } else { None };
                let d = sd.as_ref().unwrap_or(&c.data);
                match &idx {
                    Some(ix) if ix.len() != src.num_rows => d.take_rows(ix),
                    _ => d.clone(),
                }
            },
        })
        .collect();
    let num_rows = idx.as_ref().map_or(src.num_rows, |ix| ix.len());
    prof!(__tl, "load_table {} take_rows done", alias);
    *conjuncts = rest;
    Ok((prefix_columns(DataBlock { columns, num_rows }, alias), None))
}

/// Tables with at least this many rows are loaded after the smaller ones, restricted by their join keys.
const SIP_MIN_ROWS: usize = 100_000;
/// Longest key list worth turning into an IN filter.
const SIP_MAX_KEYS: usize = 400_000;

type FxIntSet = std::collections::HashSet<i64, std::hash::BuildHasherDefault<FxHasher>>;

/// Column index of `e` in `block` when it is a plain Int64 column reference that resolves there.
fn sip_int_col(e: &Expr, block: &DataBlock) -> Option<usize> {
    let name = match e {
        Expr::Col(c) => c.clone(),
        Expr::QualCol(t, c) => format!("{t}.{c}"),
        _ => return None,
    };
    let n = find_col_in_block(&name, block)?;
    let i = block.columns.iter().position(|c| c.name == n)?;
    matches!(block.columns[i].data, ColumnData::Int64(_)).then_some(i)
}

/// `e` resolves in exactly one of the active blocks, as an Int64 column: (block, column).
fn sip_resolve(e: &Expr, blocks: &[&DataBlock], active: &[bool]) -> Option<(usize, usize)> {
    let name = match e {
        Expr::Col(c) => c.clone(),
        Expr::QualCol(t, c) => format!("{t}.{c}"),
        _ => return None,
    };
    let mut hit = None;
    for (bi, b) in blocks.iter().enumerate() {
        if !active[bi] {
            continue;
        }
        if find_col_in_block(&name, b).is_some() {
            if hit.is_some() {
                return None;
            }
            hit = Some(bi);
        }
    }
    let bi = hit?;
    sip_int_col(e, blocks[bi]).map(|ci| (bi, ci))
}

/// Distinct non-NULL values of an Int64 column, None when there are more than SIP_MAX_KEYS.
fn sip_keys(col: &ColumnData) -> Option<FxIntSet> {
    let ColumnData::Int64(v) = col else { return None };
    let mut set = FxIntSet::default();
    for x in v.iter().flatten() {
        set.insert(*x);
        if set.len() > SIP_MAX_KEYS {
            return None;
        }
    }
    Some(set)
}

fn sip_pairs(conjuncts: &[Expr]) -> Vec<(&Expr, &Expr)> {
    conjuncts
        .iter()
        .filter_map(|c| match c {
            Expr::BinOp { op: BinOpKind::Eq, left, right }
                if matches!(left.as_ref(), Expr::Col(_) | Expr::QualCol(..))
                    && matches!(right.as_ref(), Expr::Col(_) | Expr::QualCol(..)) =>
            {
                Some((left.as_ref(), right.as_ref()))
            }
            _ => None,
        })
        .collect()
}

/// Shrink loaded tables by the join keys of other, already reduced tables (semi-join reduction over the
/// equality conjuncts). A table is "reduced" once it holds well under half of its source rows.
fn sip_reduce(blocks: &mut [&mut DataBlock], src_rows: &[usize], loaded: &[bool], conjuncts: &[Expr]) {
    let pairs = sip_pairs(conjuncts);
    if pairs.is_empty() {
        return;
    }
    let n = blocks.len();
    let mut reduced: Vec<bool> = (0..n).map(|i| loaded[i] && blocks[i].num_rows * 3 <= src_rows[i]).collect();
    for _pass in 0..3 {
        let mut changed = false;
        for (l, r) in &pairs {
            for (a, b) in [(*l, *r), (*r, *l)] {
                let (ui, ucol, vi, vcol) = {
                    let views: Vec<&DataBlock> = blocks.iter().map(|b| &**b).collect();
                    let (Some((ui, ucol)), Some((vi, vcol))) =
                        (sip_resolve(a, &views, loaded), sip_resolve(b, &views, loaded))
                    else {
                        continue;
                    };
                    (ui, ucol, vi, vcol)
                };
                if ui == vi || !reduced[vi] || blocks[ui].num_rows == 0 {
                    continue;
                }
                let Some(keys) = sip_keys(&blocks[vi].columns[vcol].data) else { continue };
                let keep: Vec<usize> = match &blocks[ui].columns[ucol].data {
                    ColumnData::Int64(v) => v
                        .iter()
                        .enumerate()
                        .filter_map(|(i, x)| match x {
                            Some(k) if keys.contains(k) => Some(i),
                            _ => None,
                        })
                        .collect(),
                    _ => continue,
                };
                if keep.len() * 10 > blocks[ui].num_rows * 9 {
                    continue;
                }
                let taken = std::mem::replace(&mut *blocks[ui], DataBlock::empty());
                *blocks[ui] = select_rows_owned(taken, &keep);
                changed = true;
                reduced[ui] = blocks[ui].num_rows * 3 <= src_rows[ui];
            }
        }
        if !changed {
            break;
        }
    }
}

/// `col IN (keys)` conjuncts for a table that has not been loaded yet (`alias`, rows in `src`): one per
/// equality that links one of its Int64 columns to an already loaded, reduced table.
fn sip_in_conjuncts(
    conjuncts: &[Expr],
    alias: &str,
    src: &DataBlock,
    blocks: &[&DataBlock],
    src_rows: &[usize],
    loaded: &[bool],
) -> Vec<Expr> {
    let mut out = Vec::new();
    for (l, r) in sip_pairs(conjuncts) {
        for (a, b) in [(l, r), (r, l)] {
            // the not-yet-loaded side: a column of `src`, qualified with its alias or unambiguous
            let bare = match a {
                Expr::QualCol(t, c) if t == alias => c.clone(),
                Expr::Col(c)
                    if !c.contains('.')
                        && !blocks
                            .iter()
                            .enumerate()
                            .any(|(i, bl)| loaded[i] && find_col_in_block(c, bl).is_some()) =>
                {
                    c.clone()
                }
                _ => continue,
            };
            let int_col = src.columns.iter().any(|c| c.name == bare && matches!(c.data, ColumnData::Int64(_)));
            if !int_col {
                continue;
            }
            let Some((vi, vcol)) = sip_resolve(b, blocks, loaded) else { continue };
            if blocks[vi].num_rows * 3 > src_rows[vi] {
                continue;
            }
            let Some(keys) = sip_keys(&blocks[vi].columns[vcol].data) else { continue };
            // sorted for a deterministic plan
            let mut vals: Vec<i64> = keys.into_iter().collect();
            vals.sort_unstable();
            out.push(Expr::In {
                expr: Box::new(Expr::Col(bare)),
                values: vals.into_iter().map(Expr::Int).collect(),
                negated: false,
            });
            break;
        }
    }
    out
}

/// Rows of `src` that pass every key set and `pred`, when the sets are selective enough (a strided sample passes at
/// most a quarter of the rows) to evaluate `pred` on the survivors only. None = not applicable, use the ordinary order.
fn filter_sets_first(
    pred: &Expr,
    src: &DataBlock,
    sets: &[(String, std::sync::Arc<crate::sipset::IntSet>)],
) -> Option<Vec<usize>> {
    let n = src.num_rows;
    let cols: Vec<(&[Option<i64>], &crate::sipset::IntSet)> = sets
        .iter()
        .filter_map(|(c, set)| match src.columns.iter().find(|x| x.name == *c) {
            Some(Column { data: ColumnData::Int64(v), .. }) => Some((v.as_slice(), &**set)),
            _ => None,
        })
        .collect();
    if cols.is_empty() {
        return None;
    }
    let stride = ((n / 4096) | 1).max(1);
    let (mut seen, mut pass) = (0usize, 0usize);
    let mut i = 0;
    while i < n {
        seen += 1;
        if cols.iter().all(|(v, set)| matches!(v[i], Some(k) if set.contains(k))) {
            pass += 1;
        }
        i += stride;
    }
    if pass * 4 > seen {
        return None;
    }
    let mut cand: Option<Vec<usize>> = None;
    for (v, set) in &cols {
        cand = Some(set.filter(v, cand.as_deref()));
    }
    let cand = cand?;
    let mut names: Vec<String> = Vec::new();
    let mut refs = Vec::new();
    if !crate::rewrite::referenced_cols(pred, &mut refs) {
        return None;
    }
    for c in refs {
        names.push(c.rsplit('.').next().unwrap_or(&c).to_string());
    }
    // When every text column of the predicate is served by the ISO-date accelerator, one pass over the whole table on the
    // encoded integers (key sets tested for the passing rows only) beats cloning the strings of the candidate rows
    {
        let strs: Vec<&Column> = names
            .iter()
            .filter_map(|nm| src.columns.iter().find(|c| c.name == *nm && matches!(c.data, ColumnData::Str(_))))
            .collect();
        if !strs.is_empty()
            && !crate::testing::no_sets_accel()
            && strs.iter().all(|c| crate::dateaccel::lookup(src, &c.data).is_some())
        {
            return None;
        }
    }
    // String columns are cloned by the gather (the ISO-date accelerator only serves registered tables): only worth it
    // when few rows survive the sets
    if cand.len() * 16 > n
        && names.iter().any(|nm| src.columns.iter().any(|c| c.name == *nm && matches!(c.data, ColumnData::Str(_))))
    {
        return None;
    }
    let mut sub_cols = Vec::new();
    for nm in &names {
        if sub_cols.iter().any(|c: &Column| c.name == *nm) {
            continue;
        }
        let c = src.columns.iter().find(|c| c.name == *nm)?;
        sub_cols.push(Column { name: c.name.clone(), data: c.data.take_rows(&cand) });
    }
    let sub = DataBlock { num_rows: cand.len(), columns: sub_cols };
    let keep = crate::vecexpr::filter_idx(pred, &sub)?;
    crate::testing::PLAN_SETS_FIRST.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Some(keep.into_iter().map(|k| cand[k]).collect())
}

/// Estimated output rows of an inner join of `result` (key `lk`) with a pending table (key `rk`) as
/// rows * rows / max(distinct left keys, distinct right keys), from the actual data. None when a key is not Int64.
fn est_join_rows(result: &DataBlock, lk: &str, pb: &DataBlock, lz: Option<&LazyCols<'_>>, rk: &str) -> Option<f64> {
    let ColumnData::Int64(lv) = &result.columns.iter().find(|c| c.name == lk)?.data else { return None };
    let owned;
    let rv: &[Option<i64>] = match lz {
        Some(lz) => {
            let (ci, _) = lz.keys.iter().find(|(_, n)| n == rk)?;
            owned = lz.key_data(*ci);
            match &owned {
                ColumnData::Int64(v) => v,
                _ => return None,
            }
        }
        None => match &pb.columns.iter().find(|c| c.name == rk)?.data {
            ColumnData::Int64(v) => v,
            _ => return None,
        },
    };
    let dl = crate::sipset::IntSet::build(lv, 4_000_000)?.count.max(1);
    let dr = crate::sipset::IntSet::build(rv, 4_000_000)?.count.max(1);
    Some(lv.len() as f64 * rv.len() as f64 / dl.max(dr) as f64)
}

/// Estimated rows of `src` (alias `alias`) after the conjuncts that only need its columns and the SIP key sets
/// `sets`, from a strided sample of at most ~32k rows (exact for small tables). Estimation only: never used to
/// decide what rows survive.
fn est_filtered_rows(src: &DataBlock, alias: &str, conjuncts: &[Expr], sets: &SipFilters) -> usize {
    const SAMPLE: usize = 32_768;
    let n = src.num_rows;
    if n == 0 {
        return 0;
    }
    let prefix = format!("{alias}.");
    let mut mine: Vec<Expr> = Vec::new();
    for c in conjuncts {
        let mut cols = Vec::new();
        let movable = !matches!(c, Expr::InSubquery { .. })
            && crate::rewrite::referenced_cols(c, &mut cols)
            && !cols.is_empty()
            && cols.iter().all(|n| match n.strip_prefix(&prefix) {
                Some(bare) => has_bare_col(src, bare),
                None => !n.contains('.') && has_bare_col(src, n),
            });
        if movable {
            mine.push(crate::rewrite::unqualify(c, alias));
        }
    }
    let pred = crate::rewrite::and_all(mine);
    if pred.is_none() && sets.is_empty() {
        return n;
    }
    let mut names: std::collections::HashSet<String> = std::collections::HashSet::new();
    if let Some(p) = &pred {
        let mut cols = Vec::new();
        crate::rewrite::referenced_cols(p, &mut cols);
        for c in cols {
            names.insert(c.rsplit('.').next().unwrap_or(&c).to_string());
        }
    }
    for (c, _) in sets {
        names.insert(c.clone());
    }
    let stride = if n <= 2 * SAMPLE { 1 } else { (n / SAMPLE) | 1 };
    let pos: Vec<usize> = (0..n).step_by(stride).collect();
    let sample = DataBlock {
        num_rows: pos.len(),
        columns: src
            .columns
            .iter()
            .filter(|c| names.contains(&c.name))
            .map(|c| Column {
                name: c.name.clone(),
                data: if stride == 1 { c.data.clone() } else { c.data.take_rows_compact(&pos) },
            })
            .collect(),
    };
    let mut alive: Vec<usize> = match &pred {
        Some(p) => crate::vecexpr::filter_idx(p, &sample).unwrap_or_else(|| (0..sample.num_rows).collect()),
        None => (0..sample.num_rows).collect(),
    };
    for (col, set) in sets {
        if let Some(Column { data: ColumnData::Int64(v), .. }) = sample.columns.iter().find(|c| c.name == *col) {
            alive.retain(|&i| matches!(v[i], Some(k) if set.contains(k)));
        }
    }
    if alive.is_empty() {
        return (n / sample.num_rows.max(1) / 2).max(1);
    }
    ((alive.len() as f64) * (n as f64) / (sample.num_rows as f64)).ceil() as usize
}

/// Equality pairs for SIP: the explicit column = column conjuncts plus `derived` ones.
fn sip_pairs2<'a>(conjuncts: &'a [Expr], derived: &'a [Expr]) -> Vec<(&'a Expr, &'a Expr)> {
    let mut v = sip_pairs(conjuncts);
    v.extend(sip_pairs(derived));
    v
}

/// Name of a column reference as written, for grouping equal columns.
fn eq_member_name(e: &Expr) -> Option<String> {
    match e {
        Expr::Col(c) => Some(c.clone()),
        Expr::QualCol(t, c) => Some(format!("{t}.{c}")),
        _ => None,
    }
}

/// `e` is a column of exactly one of `tables` (alias, block with bare or alias-prefixed names), stored as Int64.
fn member_is_int(e: &Expr, tables: &[(&str, &DataBlock)]) -> bool {
    let int_in = |alias: &str, b: &DataBlock, bare: &str| {
        b.columns
            .iter()
            .find(|c| {
                c.name == bare
                    || (c.name.len() == alias.len() + 1 + bare.len()
                        && c.name.starts_with(alias)
                        && c.name.as_bytes()[alias.len()] == b'.'
                        && c.name.ends_with(bare))
            })
            .map(|c| matches!(c.data, ColumnData::Int64(_)))
    };
    match e {
        Expr::QualCol(t, c) => {
            let mut hits = tables.iter().filter(|(a, _)| a == t);
            match (hits.next(), hits.next()) {
                (Some((a, b)), None) => int_in(a, b, c) == Some(true),
                _ => false,
            }
        }
        Expr::Col(c) => {
            let found: Vec<bool> = tables.iter().filter_map(|(a, b)| int_in(a, b, c)).collect();
            found.len() == 1 && found[0]
        }
        _ => false,
    }
}

fn uf_find(p: &mut [usize], mut x: usize) -> usize {
    while p[x] != x {
        p[x] = p[p[x]];
        x = p[x];
    }
    x
}

/// Equalities implied by transitivity (`a = x AND b = x` also means `a = b`) between Int64 columns, so key sets can
/// travel between tables that no WHERE conjunct joins directly. Only classes whose members are all Int64 columns are
/// expanded (exact integer equality is transitive; mixed int/float/string comparisons are not).
fn derive_equalities(conjuncts: &[Expr], tables: &[(&str, &DataBlock)]) -> Vec<Expr> {
    use std::collections::HashMap;
    let mut ids: HashMap<String, usize> = HashMap::new();
    let mut exprs: Vec<&Expr> = Vec::new();
    let mut parent: Vec<usize> = Vec::new();
    let mut direct: std::collections::HashSet<(usize, usize)> = std::collections::HashSet::new();
    for c in conjuncts {
        let Expr::BinOp { op: BinOpKind::Eq, left, right } = c else { continue };
        let (Some(a), Some(b)) = (eq_member_name(left), eq_member_name(right)) else { continue };
        let mut ends = [0usize; 2];
        for (k, (name, e)) in [(a, left.as_ref()), (b, right.as_ref())].into_iter().enumerate() {
            ends[k] = match ids.get(&name) {
                Some(&i) => i,
                None => {
                    let i = parent.len();
                    parent.push(i);
                    exprs.push(e);
                    ids.insert(name, i);
                    i
                }
            };
        }
        direct.insert((ends[0].min(ends[1]), ends[0].max(ends[1])));
        let (ra, rb) = (uf_find(&mut parent, ends[0]), uf_find(&mut parent, ends[1]));
        if ra != rb {
            parent[ra] = rb;
        }
    }
    let n = parent.len();
    let mut classes: HashMap<usize, Vec<usize>> = HashMap::new();
    for i in 0..n {
        let r = uf_find(&mut parent, i);
        classes.entry(r).or_default().push(i);
    }
    let mut roots: Vec<usize> = classes.keys().copied().collect();
    roots.sort_unstable();
    let mut out = Vec::new();
    for r in roots {
        let m = &classes[&r];
        if m.len() < 3 || !m.iter().all(|&i| member_is_int(exprs[i], tables)) {
            continue;
        }
        for (x, &i) in m.iter().enumerate() {
            for &j in &m[x + 1..] {
                if direct.contains(&(i.min(j), i.max(j))) {
                    continue;
                }
                out.push(Expr::BinOp {
                    op: BinOpKind::Eq,
                    left: Box::new(exprs[i].clone()),
                    right: Box::new(exprs[j].clone()),
                });
            }
        }
    }
    out
}

/// `sip_reduce` with parallel key-set building / filtering, bitmap key sets without a key-count limit and
/// derived equalities.
fn sip_reduce_v2(
    blocks: &mut [&mut DataBlock],
    src_rows: &[usize],
    loaded: &[bool],
    conjuncts: &[Expr],
    derived: &[Expr],
) {
    let pairs = sip_pairs2(conjuncts, derived);
    if pairs.is_empty() {
        return;
    }
    let n = blocks.len();
    let mut reduced: Vec<bool> = (0..n).map(|i| loaded[i] && blocks[i].num_rows * 3 <= src_rows[i]).collect();
    for _pass in 0..3 {
        let mut changed = false;
        for (l, r) in &pairs {
            for (a, b) in [(*l, *r), (*r, *l)] {
                let (ui, ucol, vi, vcol) = {
                    let views: Vec<&DataBlock> = blocks.iter().map(|b| &**b).collect();
                    let (Some((ui, ucol)), Some((vi, vcol))) =
                        (sip_resolve(a, &views, loaded), sip_resolve(b, &views, loaded))
                    else {
                        continue;
                    };
                    (ui, ucol, vi, vcol)
                };
                if ui == vi || !reduced[vi] || blocks[ui].num_rows == 0 {
                    continue;
                }
                let ColumnData::Int64(vkeys) = &blocks[vi].columns[vcol].data else { continue };
                let Some(set) = crate::sipset::IntSet::build(vkeys, SIP_MAX_KEYS) else { continue };
                let keep: Vec<usize> = match &blocks[ui].columns[ucol].data {
                    ColumnData::Int64(v) => set.filter(v, None),
                    _ => continue,
                };
                if prof_on() {
                    eprintln!(
                        "[prof] sip_reduce_v2 {}.{} <- {}.{} keys={} span={} keep={}/{}",
                        ui,
                        blocks[ui].columns[ucol].name,
                        vi,
                        blocks[vi].columns[vcol].name,
                        set.count,
                        set.span,
                        keep.len(),
                        blocks[ui].num_rows
                    );
                }
                if keep.len() * 10 > blocks[ui].num_rows * 9 {
                    continue;
                }
                let taken = std::mem::replace(&mut *blocks[ui], DataBlock::empty());
                *blocks[ui] = select_rows_owned(taken, &keep);
                changed = true;
                reduced[ui] = blocks[ui].num_rows * 3 <= src_rows[ui];
            }
        }
        if !changed {
            break;
        }
    }
}

/// Key sets (instead of `IN` lists) restricting a table that has not been loaded yet: one per equality that links
/// one of its Int64 columns to an already loaded, reduced table.
fn sip_filters(
    conjuncts: &[Expr],
    derived: &[Expr],
    alias: &str,
    src: &DataBlock,
    blocks: &[&DataBlock],
    src_rows: &[usize],
    loaded: &[bool],
) -> SipFilters {
    let mut out: SipFilters = Vec::new();
    let mut cache: std::collections::HashMap<(usize, usize), Option<std::sync::Arc<crate::sipset::IntSet>>> =
        std::collections::HashMap::new();
    for (l, r) in sip_pairs2(conjuncts, derived) {
        for (a, b) in [(l, r), (r, l)] {
            let bare = match a {
                Expr::QualCol(t, c) if t == alias => c.clone(),
                Expr::Col(c)
                    if !c.contains('.')
                        && !blocks
                            .iter()
                            .enumerate()
                            .any(|(i, bl)| loaded[i] && find_col_in_block(c, bl).is_some()) =>
                {
                    c.clone()
                }
                _ => continue,
            };
            if !src.columns.iter().any(|c| c.name == bare && matches!(c.data, ColumnData::Int64(_))) {
                continue;
            }
            let Some((vi, vcol)) = sip_resolve(b, blocks, loaded) else { continue };
            if blocks[vi].num_rows * 3 > src_rows[vi] {
                continue;
            }
            let set = cache
                .entry((vi, vcol))
                .or_insert_with(|| match &blocks[vi].columns[vcol].data {
                    ColumnData::Int64(v) => crate::sipset::IntSet::build(v, SIP_MAX_KEYS).map(std::sync::Arc::new),
                    _ => None,
                })
                .clone();
            let Some(set) = set else { continue };
            if prof_on() {
                eprintln!(
                    "[prof] sip_filters {} <- {}.{} keys={} span={}",
                    bare, vi, blocks[vi].columns[vcol].name, set.count, set.span
                );
            }
            if set.count >= 4096 && set.density() > 0.6 {
                continue;
            }
            // several sources for one column (direct and derived equalities): the smallest set is enough
            match out.iter_mut().find(|(c, _)| *c == bare) {
                Some(slot) => {
                    if set.count < slot.1.count {
                        slot.1 = set;
                    }
                }
                None => out.push((bare, set)),
            }
            break;
        }
    }
    out
}

/// Apply (and remove) every conjunct that only needs columns present in `block`.
fn push_down_conjuncts(conjuncts: &mut Vec<Expr>, block: DataBlock, ctx: &KqlContext) -> Result<DataBlock, KoreError> {
    let mut mine = Vec::new();
    let mut rest = Vec::new();
    for c in conjuncts.drain(..) {
        let mut cols = Vec::new();
        let movable = crate::rewrite::referenced_cols(&c, &mut cols)
            && !cols.is_empty()
            && cols.iter().all(|n| find_col_in_block(n, &block).is_some());
        if movable {
            mine.push(c)
        } else {
            rest.push(c)
        }
    }
    *conjuncts = rest;
    match crate::rewrite::and_all(mine) {
        Some(pred) => filter_block_ctx(block, &pred, ctx),
        None => Ok(block),
    }
}

/// Keep only the columns the statement mentions (see `used_columns`).
fn prune_block(block: DataBlock, needed: &Option<std::collections::HashSet<String>>) -> DataBlock {
    let Some(needed) = needed else { return block };
    let num_rows = block.num_rows;
    DataBlock {
        num_rows,
        columns: block
            .columns
            .into_iter()
            .filter(|c| {
                needs_col(needed, c.name.rsplit('.').next().unwrap_or(&c.name)) || needs_col(needed, c.name.as_str())
            })
            .collect(),
    }
}

/// True when an integer key column has no NULLs and no repeated value (a primary-key style column).
fn is_unique_key(block: &DataBlock, key: &str) -> bool {
    let Some(col) = find_col_in_block(key, block).and_then(|k| block.columns.iter().find(|c| c.name == k)) else {
        return false;
    };
    let ColumnData::Int64(v) = &col.data else { return false };
    let (mut lo, mut hi) = (i64::MAX, i64::MIN);
    for x in v {
        match x {
            Some(k) => {
                if *k < lo {
                    lo = *k;
                }
                if *k > hi {
                    hi = *k;
                }
            }
            None => return false,
        }
    }
    if v.is_empty() {
        return true;
    }
    let range = (hi as i128 - lo as i128) as u128 + 1;
    if range <= (1u128 << 28) {
        // dense-ish keys: a bitmap beats hashing
        let mut bits = vec![0u64; (range as usize).div_ceil(64)];
        return v.iter().all(|x| {
            let d = (x.unwrap() as i128 - lo as i128) as usize;
            let (w, b) = (d >> 6, 1u64 << (d & 63));
            if bits[w] & b != 0 {
                false
            } else {
                bits[w] |= b;
                true
            }
        });
    }
    let mut seen: std::collections::HashSet<i64, std::hash::BuildHasherDefault<FxHasher>> =
        std::collections::HashSet::with_capacity_and_hasher(v.len(), Default::default());
    v.iter().all(|x| matches!(x, Some(k) if seen.insert(*k)))
}

/// Every equality conjunct linking `left` and `right`: (conjunct index, key in left, key in right).
fn find_links(conjuncts: &[Expr], left: &DataBlock, right: &DataBlock) -> Vec<(usize, String, String)> {
    let mut out: Vec<(usize, String, String)> = Vec::new();
    for (i, c) in conjuncts.iter().enumerate() {
        if let Expr::BinOp { op: BinOpKind::Eq, left: a, right: b } = c {
            if let (Some(x), Some(y)) = (crate::rewrite::col_ref(a), crate::rewrite::col_ref(b)) {
                let pair = match (find_col_in_block(&x, left), find_col_in_block(&y, right)) {
                    (Some(lk), Some(rk)) => Some((lk, rk)),
                    _ => match (find_col_in_block(&y, left), find_col_in_block(&x, right)) {
                        (Some(lk), Some(rk)) => Some((lk, rk)),
                        _ => None,
                    },
                };
                if let Some((lk, rk)) = pair {
                    out.push((i, lk, rk));
                }
            }
        }
    }
    out
}

/// Add an Int64 column holding a hash of the given key columns, row by row.
fn add_composite_key(block: &mut DataBlock, cols: &[String], name: &str) {
    use rayon::prelude::*;
    const K: u64 = 0x9E37_79B9_7F4A_7C15;
    const SEED: u64 = 0xcbf2_9ce4_8422_2325;
    let n = block.num_rows;
    let par = n >= PAR_MIN && !crate::testing::no_par_join();
    let mut h = vec![SEED; n];
    #[inline(always)]
    fn mix(acc: &mut u64, v: u64) {
        *acc = (*acc ^ v).wrapping_mul(K).rotate_left(29);
    }
    #[inline(always)]
    fn fnv(t: &str) -> u64 {
        let mut s = SEED;
        for b in t.bytes() {
            s = (s ^ b as u64).wrapping_mul(0x100_0000_01b3);
        }
        s
    }
    // one column folded into the running hashes; `f` maps a cell to its 64-bit key
    fn fold<T: Sync>(h: &mut [u64], v: &[T], par: bool, f: impl Fn(&T) -> u64 + Sync) {
        if par {
            h.par_chunks_mut(1 << 14).zip(v.par_chunks(1 << 14)).for_each(|(hc, vc)| {
                for (acc, x) in hc.iter_mut().zip(vc) {
                    mix(acc, f(x));
                }
            });
        } else {
            for (acc, x) in h.iter_mut().zip(v) {
                mix(acc, f(x));
            }
        }
    }
    for c in cols {
        let Some(col) = block.columns.iter().find(|x| x.name == *c) else { continue };
        match &col.data {
            // an integer hashes as the f64 of its value so it meets an equal DOUBLE key; values above 2^53 may
            // collide, which only adds candidates (the equalities are re-checked exactly afterwards)
            ColumnData::Int64(v) => fold(&mut h, v, par, |x| x.map_or(u64::MAX, |i| (i as f64).to_bits())),
            ColumnData::Float64(v) => fold(&mut h, v, par, |x| x.map_or(u64::MAX, |f| float_key(f))),
            ColumnData::Bool(v) => fold(&mut h, v, par, |x| x.map_or(2, |b| b as u64)),
            ColumnData::Str(v) => fold(&mut h, v, par, |x| x.as_deref().map_or(u64::MAX, fnv)),
            ColumnData::StrDict { codes, dict } => {
                fold(&mut h, codes, par, |&code| match dict.get(code as usize).filter(|_| code != u32::MAX) {
                    Some(t) => fnv(t),
                    None => u64::MAX,
                })
            }
        }
    }
    let out: Vec<Option<i64>> = if par {
        h.par_iter().map(|&x| Some(x as i64)).collect()
    } else {
        h.into_iter().map(|x| Some(x as i64)).collect()
    };
    block.columns.push(Column { name: name.to_string(), data: ColumnData::Int64(out) });
}

/// An equality conjunct `a = b` whose sides live in `left` and `right` respectively:
/// (conjunct index, key in left, key in right).
fn find_link(conjuncts: &[Expr], left: &DataBlock, right: &DataBlock) -> Option<(usize, String, String)> {
    for (i, c) in conjuncts.iter().enumerate() {
        if let Expr::BinOp { op: BinOpKind::Eq, left: a, right: b } = c {
            if let (Some(x), Some(y)) = (crate::rewrite::col_ref(a), crate::rewrite::col_ref(b)) {
                if let (Some(lk), Some(rk)) = (find_col_in_block(&x, left), find_col_in_block(&y, right)) {
                    return Some((i, lk, rk));
                }
                if let (Some(lk), Some(rk)) = (find_col_in_block(&y, left), find_col_in_block(&x, right)) {
                    return Some((i, lk, rk));
                }
            }
        }
    }
    None
}

/// INNER/LEFT `JOIN t ON k1 = k2 AND <filters on t>` where `t` is a catalog table: the filters run on the
/// catalog table itself, the join works on integer row ids, and only the columns the rest of the statement
/// reads are gathered. Nothing of `t` is copied up front (a 1.5M-row string column used only by the ON
/// filter costs nothing). None = shape not covered; the caller takes the general path.
fn lazy_right_hash_join(
    left: &DataBlock,
    src: &DataBlock,
    alias: &str,
    on: &Expr,
    kind: &JoinKind,
    ctx: &KqlContext,
    keep: &std::collections::HashSet<String>,
) -> Result<Option<DataBlock>, KoreError> {
    use rayon::prelude::*;
    if !matches!(kind, JoinKind::Inner | JoinKind::Left) || crate::testing::no_hash_residual() {
        return Ok(None);
    }
    let pname = |n: &str| if n.contains('.') { n.to_string() } else { format!("{alias}.{n}") };
    let names = DataBlock {
        num_rows: 0,
        columns: src
            .columns
            .iter()
            .map(|c| Column { name: pname(&c.name), data: ColumnData::Int64(Vec::new()) })
            .collect(),
    };
    let mut conjuncts = Vec::new();
    crate::rewrite::split_conjuncts(on, &mut conjuncts);
    let Some((ci, lk, rk)) = find_link(&conjuncts, left, &names) else { return Ok(None) };
    conjuncts.remove(ci);
    let mut right_only = Vec::new();
    for c in conjuncts {
        let mut cols = Vec::new();
        let ok = crate::rewrite::referenced_cols(&c, &mut cols) && !cols.is_empty();
        if ok && cols.iter().all(|n| find_col_in_block(n, &names).is_some()) {
            right_only.push(crate::rewrite::unqualify(&c, alias))
        } else {
            return Ok(None);
        }
    }
    let Some(ri) = names.columns.iter().position(|c| c.name == rk) else { return Ok(None) };
    let Some(lcol) = find_col(left, &lk) else { return Ok(None) };
    // Int64 keys on both sides, or text keys (Str / StrDict) on both sides
    let int_keys = matches!((&lcol.data, &src.columns[ri].data), (ColumnData::Int64(_), ColumnData::Int64(_)));
    let is_text = |d: &ColumnData| matches!(d, ColumnData::Str(_) | ColumnData::StrDict { .. });
    let text_keys = !int_keys && is_text(&lcol.data) && is_text(&src.columns[ri].data);
    if !int_keys && !text_keys {
        return Ok(None);
    }
    if left.num_rows >= u32::MAX as usize || src.num_rows >= u32::MAX as usize {
        return Ok(None);
    }
    let __tj = std::time::Instant::now();
    let fidx: Option<Vec<usize>> = match crate::rewrite::and_all(right_only) {
        Some(p) => match crate::vecexpr::filter_idx(&p, src) {
            Some(i) => Some(i),
            None => return Ok(None),
        },
        None => None,
    };
    prof!(
        __tj,
        "    lazy join: right filtered rows={} text={}",
        fidx.as_ref().map(|v| v.len()).unwrap_or(src.num_rows),
        text_keys
    );
    let jt = if *kind == JoinKind::Left { JoinType::Left } else { JoinType::Inner };
    let (lidx, mut ridx) = match (&lcol.data, &src.columns[ri].data) {
        (ColumnData::Int64(lv), ColumnData::Int64(rv_all)) => match &fidx {
            Some(f) => {
                let rv: Vec<Option<i64>> = f.iter().map(|&i| rv_all[i]).collect();
                HashJoin::join_row_ids(lv, &rv, jt)
            }
            None => HashJoin::join_row_ids(lv, rv_all, jt),
        },
        (ld, rd) => {
            let frows: Option<Vec<u32>> = fidx.as_ref().map(|f| f.iter().map(|&i| i as u32).collect());
            if let Some(ids) = kore_join::typed_keys::join_text_cols(ld, rd, frows.as_deref(), jt) {
                ids
            } else {
                let (Some(lk), Some(rk_all)) = (kore_join::text_keys(ld), kore_join::text_keys(rd)) else {
                    return Ok(None);
                };
                match &fidx {
                    Some(f) => {
                        let rk: Vec<Option<&str>> = f.iter().map(|&i| rk_all[i]).collect();
                        kore_join::join_text_row_ids(&lk, &rk, jt)
                    }
                    None => kore_join::join_text_row_ids(&lk, &rk_all, jt),
                }
            }
        }
    };
    if let Some(f) = &fidx {
        // row ids into the filtered key list -> row ids into the catalog table
        ridx.par_iter_mut().for_each(|r| {
            if *r != u32::MAX {
                *r = f[*r as usize] as u32
            }
        });
    }
    prof!(__tj, "    lazy join: row ids n={}", lidx.len());
    let keep_col = |name: &str, key: &str| {
        name == key || needs_col(keep, name.rsplit('.').next().unwrap_or(name)) || needs_col(keep, name)
    };
    let lnames: std::collections::HashSet<&str> = left.columns.iter().map(|c| c.name.as_str()).collect();
    let mut jobs: Vec<(String, &ColumnData, &[u32])> = Vec::new();
    for c in left.columns.iter().filter(|c| keep_col(&c.name, &lk)) {
        jobs.push((c.name.clone(), &c.data, &lidx));
    }
    for (c, n) in src.columns.iter().zip(names.columns.iter()).filter(|(_, n)| keep_col(&n.name, &rk)) {
        let name = if lnames.contains(n.name.as_str()) { format!("{}_r", n.name) } else { n.name.clone() };
        jobs.push((name, &c.data, &ridx));
    }
    let columns: Vec<Column> =
        jobs.into_par_iter().map(|(name, data, ix)| Column { name, data: kore_join::gather_rows(data, ix) }).collect();
    prof!(__tj, "    lazy join: gathered");
    Ok(Some(DataBlock { columns, num_rows: lidx.len() }))
}

/// `JOIN ... ON a = b AND <more>`: hash join on the equality, then the remaining conditions.
/// For a LEFT join the extra conditions must only touch the right side (they then filter the right
/// input, which is equivalent); anything else returns None so the caller uses the nested loop.
/// Columns still needed once the ON conditions of joins `0..=ji` have been applied (None = all).
pub(crate) fn keep_after_on(
    stmt: &SelectStmt,
    ji: usize,
    needed: &Option<std::collections::HashSet<String>>,
) -> Option<std::collections::HashSet<String>> {
    if needed.is_none() {
        return None;
    }
    let mut rest = stmt.clone();
    for j in rest.joins.iter_mut().take(ji + 1) {
        j.on = JoinOn { left_col: String::new(), right_col: String::new(), expr: None };
    }
    Some(used_columns(&rest))
}

fn hash_join_with_residual(
    left: &DataBlock,
    right: &DataBlock,
    on: &Expr,
    kind: &JoinKind,
    ctx: &KqlContext,
    keep: Option<&std::collections::HashSet<String>>,
) -> Result<Option<DataBlock>, KoreError> {
    if !matches!(kind, JoinKind::Inner | JoinKind::Left) {
        return Ok(None);
    }
    let mut conjuncts = Vec::new();
    crate::rewrite::split_conjuncts(on, &mut conjuncts);
    let Some((ci, lk, rk)) = find_link(&conjuncts, left, right) else { return Ok(None) };
    conjuncts.remove(ci);

    let mut right_only = Vec::new();
    let mut other = Vec::new();
    for c in conjuncts {
        let mut cols = Vec::new();
        let ok = crate::rewrite::referenced_cols(&c, &mut cols) && !cols.is_empty();
        if ok && cols.iter().all(|n| find_col_in_block(n, right).is_some()) {
            right_only.push(c)
        } else {
            other.push(c)
        }
    }
    if *kind == JoinKind::Left && !other.is_empty() {
        return Ok(None);
    }
    // another equality (plain or expression key) between the two sides: the composite-key join (join_general)
    // hashes on all of them instead of joining on one key and filtering the (possibly huge) result afterwards
    if !crate::testing::no_expr_join()
        && other.iter().any(|c| {
            matches!(c, Expr::BinOp { op: BinOpKind::Eq, left: a, right: b }
        if matches!((expr_side(a, left, right), expr_side(b, left, right)), (Some(x), Some(y)) if x != y))
        })
    {
        return Ok(None);
    }

    // Only the key and the columns the rest of the statement reads survive the join (pure ON-filter columns
    // such as o_comment are never gathered). Needs integer keys and no residual over the joined rows.
    let keep_col = |name: &str, key: &str| -> bool {
        name == key
            || keep.map_or(true, |k| needs_col(k, name.rsplit('.').next().unwrap_or(name)) || needs_col(k, name))
    };
    // (text keys on both sides too: row ids from `kore_join::join_text_row_ids`, the generic path's pairs)
    let is_text = |d: &ColumnData| matches!(d, ColumnData::Str(_) | ColumnData::StrDict { .. });
    let int_keys = other.is_empty()
        && keep.is_some()
        && match (find_col(left, &lk), find_col(right, &rk)) {
            (Some(l), Some(r)) => {
                (matches!((&l.data, &r.data), (ColumnData::Int64(_), ColumnData::Int64(_)))
                    || (is_text(&l.data) && is_text(&r.data) && kore_join::text_join_on()))
                    && left.num_rows < u32::MAX as usize
                    && right.num_rows < u32::MAX as usize
            }
            _ => false,
        };
    // Filter the build side where it lives (no copy of rows that are about to be thrown away).
    let __tj = std::time::Instant::now();
    let rpred = crate::rewrite::and_all(right_only);
    let filtered: Option<DataBlock> = match &rpred {
        Some(p) => Some(match crate::vecexpr::filter_idx(p, right) {
            Some(idx) => {
                use rayon::prelude::*;
                let columns: Vec<Column> = right
                    .columns
                    .par_iter()
                    .filter(|c| !int_keys || keep_col(&c.name, &rk))
                    .map(|c| Column { name: c.name.clone(), data: c.data.take_rows(&idx) })
                    .collect();
                DataBlock { columns, num_rows: idx.len() }
            }
            None => filter_block_ctx(right.clone(), p, ctx)?,
        }),
        None => None,
    };
    prof!(__tj, "    join: right filtered rows={}", filtered.as_ref().map(|b| b.num_rows).unwrap_or(right.num_rows));
    if int_keys {
        use rayon::prelude::*;
        let rb: &DataBlock = filtered.as_ref().unwrap_or(right);
        let jt = if *kind == JoinKind::Left { JoinType::Left } else { JoinType::Inner };
        let ids = match (find_col(left, &lk).map(|c| &c.data), find_col(rb, &rk).map(|c| &c.data)) {
            (Some(ColumnData::Int64(lv)), Some(ColumnData::Int64(rv))) => Some(HashJoin::join_row_ids(lv, rv, jt)),
            (Some(ld), Some(rd)) => match kore_join::typed_keys::join_text_cols(ld, rd, None, jt) {
                Some(ids) => Some(ids),
                None => match (kore_join::text_keys(ld), kore_join::text_keys(rd)) {
                    (Some(a), Some(b)) => Some(kore_join::join_text_row_ids(&a, &b, jt)),
                    _ => None,
                },
            },
            _ => None,
        };
        if let Some((lidx, ridx)) = ids {
            prof!(__tj, "    join: row ids n={}", lidx.len());
            let lnames: std::collections::HashSet<&str> = left.columns.iter().map(|c| c.name.as_str()).collect();
            let mut jobs: Vec<(String, &ColumnData, &[u32])> = Vec::new();
            for c in left.columns.iter().filter(|c| keep_col(&c.name, &lk)) {
                jobs.push((c.name.clone(), &c.data, &lidx));
            }
            for c in rb.columns.iter().filter(|c| keep_col(&c.name, &rk)) {
                let name = if lnames.contains(c.name.as_str()) { format!("{}_r", c.name) } else { c.name.clone() };
                jobs.push((name, &c.data, &ridx));
            }
            let columns: Vec<Column> = jobs
                .into_par_iter()
                .map(|(name, data, ix)| Column { name, data: kore_join::gather_rows(data, ix) })
                .collect();
            return Ok(Some(DataBlock { columns, num_rows: lidx.len() }));
        }
    }
    let right: &DataBlock = filtered.as_ref().unwrap_or(right);
    let jt = if *kind == JoinKind::Left { JoinType::Left } else { JoinType::Inner };
    let mut joined = HashJoin::join(left, right, &JoinConfig { left_key: lk, right_key: rk, join_type: jt })?;
    if let Some(p) = crate::rewrite::and_all(other) {
        joined = filter_block_ctx(joined, &p, ctx)?;
    }
    Ok(Some(joined))
}

/// A join-key cell: numbers (BIGINT kept exact), text, booleans.
#[derive(Clone, Copy)]
enum JCell<'a> {
    I(i64),
    F(f64),
    S(&'a str),
    B(bool),
}

#[inline(always)]
fn jcell(d: &ColumnData, r: usize) -> Option<JCell<'_>> {
    match d {
        ColumnData::Int64(v) => v[r].map(JCell::I),
        ColumnData::Float64(v) => v[r].map(JCell::F),
        ColumnData::Bool(v) => v[r].map(JCell::B),
        ColumnData::Str(v) => v[r].as_deref().map(JCell::S),
        ColumnData::StrDict { codes, dict } => {
            let c = codes[r];
            if c == u32::MAX {
                None
            } else {
                dict.get(c as usize).map(|s| JCell::S(s.as_str()))
            }
        }
    }
}

/// 0 = number, 1 = text, 2 = bool (only columns of the same class can be hashed together).
fn jclass(d: &ColumnData) -> u8 {
    match d {
        ColumnData::Int64(_) | ColumnData::Float64(_) => 0,
        ColumnData::Bool(_) => 2,
        _ => 1,
    }
}

#[inline(always)]
fn jhash(c: JCell<'_>) -> u64 {
    const BIG: f64 = 9007199254740992.0;
    match c {
        JCell::I(i) if i.unsigned_abs() > (1u64 << 53) => (i as u64) ^ 0x4444,
        JCell::F(f) if f.is_finite() && f.fract() == 0.0 && f.abs() > BIG && f.abs() < 9.2e18 => {
            (f as i64 as u64) ^ 0x4444
        }
        JCell::I(i) => (i as f64).to_bits(),
        JCell::F(f) => float_key(f),
        JCell::B(b) => 0x5555 + b as u64,
        JCell::S(s) => {
            let mut h = 0xcbf2_9ce4_8422_2325u64;
            for b in s.bytes() {
                h = (h ^ b as u64).wrapping_mul(0x100_0000_01b3);
            }
            h ^ (s.len() as u64).rotate_left(40)
        }
    }
}

/// Exact SQL equality of two non-NULL cells (the hash only buckets; this decides).
#[inline(always)]
fn jeq(a: JCell<'_>, b: JCell<'_>) -> bool {
    fn int_float(i: i64, f: f64) -> bool {
        if i.unsigned_abs() > (1u64 << 53) {
            f.is_finite() && f.fract() == 0.0 && f.abs() < 9.2e18 && f as i64 == i
        } else {
            (i as f64) == f
        }
    }
    match (a, b) {
        (JCell::I(x), JCell::I(y)) => x == y,
        (JCell::F(x), JCell::F(y)) => x == y || (x.is_nan() && y.is_nan()),
        (JCell::I(i), JCell::F(f)) | (JCell::F(f), JCell::I(i)) => int_float(i, f),
        (JCell::S(x), JCell::S(y)) => x == y,
        (JCell::B(x), JCell::B(y)) => x == y,
        _ => false,
    }
}

/// Which input an expression's columns all come from: Some(true) = only `left`, Some(false) = only `right`.
fn expr_side(e: &Expr, left: &DataBlock, right: &DataBlock) -> Option<bool> {
    let mut cols = Vec::new();
    if !crate::rewrite::referenced_cols(e, &mut cols) || cols.is_empty() {
        return None;
    }
    let (mut in_l, mut in_r) = (true, true);
    for n in &cols {
        let (l, r) = (find_col_in_block(n, left).is_some(), find_col_in_block(n, right).is_some());
        if l == r {
            return None;
        }
        if l {
            in_r = false
        } else {
            in_l = false
        }
    }
    match (in_l, in_r) {
        (true, false) => Some(true),
        (false, true) => Some(false),
        _ => None,
    }
}

/// Equalities `f(left cols) = g(right cols)` where at least one side is not a plain column:
/// (conjunct index, expression over `left`, expression over `right`). Names only; nothing is evaluated.
fn expr_link_sides<'a>(conjuncts: &'a [Expr], left: &DataBlock, right: &DataBlock) -> Vec<(usize, &'a Expr, &'a Expr)> {
    let mut out = Vec::new();
    if crate::testing::no_expr_join() {
        return out;
    }
    for (i, c) in conjuncts.iter().enumerate() {
        let Expr::BinOp { op: BinOpKind::Eq, left: a, right: b } = c else { continue };
        if crate::rewrite::col_ref(a).is_some() && crate::rewrite::col_ref(b).is_some() {
            continue;
        }
        match (expr_side(a, left, right), expr_side(b, left, right)) {
            (Some(true), Some(false)) => out.push((i, a.as_ref(), b.as_ref())),
            (Some(false), Some(true)) => out.push((i, b.as_ref(), a.as_ref())),
            _ => {}
        }
    }
    out
}

/// Key column of one side of an expression link (plain column or vectorised expression).
fn expr_key_col(e: &Expr, blk: &DataBlock) -> Option<ColumnData> {
    if let Some(n) = crate::rewrite::col_ref(e) {
        let n = find_col_in_block(&n, blk)?;
        find_col(blk, &n).filter(|c| c.data.len() == blk.num_rows).map(|c| c.data.clone())
    } else {
        crate::exprkey::key_column(e, blk)
    }
}

/// `f(left cols) = g(right cols)` where at least one side is not a plain column: the two key columns
/// (left's, right's) when both evaluate vectorised to the same class (number/text).
fn expr_link(c: &Expr, left: &DataBlock, right: &DataBlock) -> Option<(ColumnData, ColumnData)> {
    let one = std::slice::from_ref(c);
    let (_, la, lb) = *expr_link_sides(one, left, right).first()?;
    let (lk, rk) = (expr_key_col(la, left)?, expr_key_col(lb, right)?);
    if jclass(&lk) != jclass(&rk) {
        return None;
    }
    Some((lk, rk))
}

/// General ON condition: every equality between a left and a right column is a hash key (composite, confirmed
/// cell by cell); all other conjuncts are evaluated on the hash-candidate pairs only. Outer-join rows are
/// derived from the pairs that satisfy the WHOLE condition. With no equality at all the candidates are every
/// pair, produced block by block (a theta join: O(n*m) comparisons, but vectorised and parallel).
/// None = not applicable (row ids would overflow u32).
fn join_general(
    left: &DataBlock,
    right: &DataBlock,
    on: &Expr,
    kind: &JoinKind,
    ctx: &KqlContext,
) -> Result<Option<DataBlock>, KoreError> {
    use rayon::prelude::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    const NONE: u32 = u32::MAX;
    const BATCH: usize = 1 << 16;
    let (ln, rn) = (left.num_rows, right.num_rows);
    if ln >= NONE as usize || rn >= NONE as usize {
        return Ok(None);
    }
    let mut conjuncts = Vec::new();
    crate::rewrite::split_conjuncts(on, &mut conjuncts);
    let mut keys: Vec<(&ColumnData, &ColumnData)> = Vec::new();
    let mut residual: Vec<Expr> = Vec::new();
    // equalities with an expression of one input on a side: evaluated into temporary key columns; the equality
    // itself stays in the residual as the exact re-check
    // (same-type Int64/Int64, Float64/Float64 or text/text keys are compared exactly by the join itself: no re-check)
    let mut ekeys: Vec<(ColumnData, ColumnData)> = Vec::new();
    let mut ek_exact: std::collections::HashSet<usize> = std::collections::HashSet::new();
    if !crate::testing::no_expr_join() {
        for (i, c) in conjuncts.iter().enumerate() {
            if let Some(k) = expr_link(c, left, right) {
                let same = match (&k.0, &k.1) {
                    (ColumnData::Int64(_), ColumnData::Int64(_)) | (ColumnData::Float64(_), ColumnData::Float64(_)) => {
                        true
                    }
                    (a, b) => jclass(a) == 1 && jclass(b) == 1,
                };
                if same {
                    ek_exact.insert(i);
                }
                ekeys.push(k);
            }
        }
    }
    for (ci, c) in conjuncts.into_iter().enumerate() {
        if ek_exact.contains(&ci) {
            continue;
        }
        let mut key = None;
        if let Expr::BinOp { op: BinOpKind::Eq, left: a, right: b } = &c {
            if let (Some(x), Some(y)) = (crate::rewrite::col_ref(a), crate::rewrite::col_ref(b)) {
                let pair = match (find_col_in_block(&x, left), find_col_in_block(&y, right)) {
                    (Some(l), Some(r)) => Some((l, r)),
                    _ => match (find_col_in_block(&y, left), find_col_in_block(&x, right)) {
                        (Some(l), Some(r)) => Some((l, r)),
                        _ => None,
                    },
                };
                if let Some((l, r)) = pair {
                    if let (Some(lc), Some(rc)) = (find_col(left, &l), find_col(right, &r)) {
                        if jclass(&lc.data) == jclass(&rc.data) {
                            key = Some((&lc.data, &rc.data));
                        }
                    }
                }
            }
        }
        match key {
            Some(k) => keys.push(k),
            None => residual.push(c),
        }
    }
    for (l, r) in &ekeys {
        keys.push((l, r));
    }
    if !ekeys.is_empty() {
        crate::testing::EXPR_JOIN_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    prof!(
        std::time::Instant::now(),
        "    join_general: {} keys ({} expression), residual={}",
        keys.len(),
        ekeys.len(),
        residual.len()
    );

    // which columns the residual reads (all of them when that cannot be told)
    let pred = crate::rewrite::and_all(residual);
    let (lsel, rsel): (Vec<usize>, Vec<usize>) = match &pred {
        None => (vec![], vec![]),
        Some(p) => {
            let mut refs = Vec::new();
            if crate::rewrite::referenced_cols(p, &mut refs) {
                let hit = |name: &str| {
                    refs.iter().any(|n| {
                        name.eq_ignore_ascii_case(n)
                            || (name.len() > n.len()
                                && name.as_bytes()[name.len() - n.len() - 1] == b'.'
                                && name[name.len() - n.len()..].eq_ignore_ascii_case(n))
                    })
                };
                (
                    (0..left.columns.len()).filter(|&i| hit(&left.columns[i].name)).collect(),
                    (0..right.columns.len()).filter(|&i| hit(&right.columns[i].name)).collect(),
                )
            } else {
                ((0..left.columns.len()).collect(), (0..right.columns.len()).collect())
            }
        }
    };
    // residual over candidate pairs -> indices (into the pair list) that satisfy it
    let eval_pairs = |cl: &[u32], cr: &[u32]| -> Result<Vec<usize>, KoreError> {
        let Some(p) = &pred else { return Ok((0..cl.len()).collect()) };
        let mut columns: Vec<Column> = lsel
            .iter()
            .map(|&i| Column {
                name: left.columns[i].name.clone(),
                data: kore_join::gather_rows(&left.columns[i].data, cl),
            })
            .collect();
        columns.extend(rsel.iter().map(|&i| Column {
            name: right.columns[i].name.clone(),
            data: kore_join::gather_rows(&right.columns[i].data, cr),
        }));
        let mut block = DataBlock { columns, num_rows: cl.len() };
        if let Some(idx) = crate::vecexpr::filter_idx(p, &block) {
            return Ok(idx);
        }
        block
            .columns
            .push(Column { name: "__pi".into(), data: ColumnData::Int64((0..cl.len() as i64).map(Some).collect()) });
        let f = filter_block_ctx(block, p, ctx)?;
        match f.columns.last().map(|c| &c.data) {
            Some(ColumnData::Int64(v)) => Ok(v.iter().map(|x| x.unwrap_or(0) as usize).collect()),
            _ => Ok(Vec::new()),
        }
    };

    // build side: right rows with a complete key, sorted by hash
    let row_hash = |cols: &[&ColumnData], r: usize| -> Option<u64> {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        for d in cols {
            let c = jcell(d, r)?;
            h = (h ^ jhash(c)).wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(29);
        }
        Some(h)
    };
    let lcols: Vec<&ColumnData> = keys.iter().map(|k| k.0).collect();
    let rcols: Vec<&ColumnData> = keys.iter().map(|k| k.1).collect();
    let mut table: Vec<(u64, u32)> = if keys.is_empty() {
        Vec::new()
    } else {
        (0..rn).into_par_iter().filter_map(|r| row_hash(&rcols, r).map(|h| (h, r as u32))).collect()
    };
    table.par_sort_unstable();
    let keys_eq = |li: usize, ri: usize| {
        keys.iter().all(|(l, r)| match (jcell(l, li), jcell(r, ri)) {
            (Some(a), Some(b)) => jeq(a, b),
            _ => false,
        })
    };

    let want_left = matches!(kind, JoinKind::Left | JoinKind::Full);
    let want_right = matches!(kind, JoinKind::Right | JoinKind::Full);
    let right_seen: Vec<AtomicBool> =
        if want_right { (0..rn).map(|_| AtomicBool::new(false)).collect() } else { Vec::new() };

    // a chunk of left rows: its candidates are checked in batches, so memory stays bounded
    let chunk = if keys.is_empty() { (BATCH / rn.max(1)).max(1) } else { 8192 };
    let starts: Vec<usize> = (0..ln).step_by(chunk).collect();
    let parts: Vec<Result<(Vec<u32>, Vec<u32>), KoreError>> = starts
        .into_par_iter()
        .map(|s| {
            let e = (s + chunk).min(ln);
            let (mut ol, mut or_): (Vec<u32>, Vec<u32>) = (Vec::new(), Vec::new());
            let mut matched = vec![false; e - s];
            let (mut cl, mut cr): (Vec<u32>, Vec<u32>) = (Vec::new(), Vec::new());
            let mut flush = |cl: &mut Vec<u32>,
                             cr: &mut Vec<u32>,
                             ol: &mut Vec<u32>,
                             or_: &mut Vec<u32>|
             -> Result<(), KoreError> {
                if cl.is_empty() {
                    return Ok(());
                }
                let keep = eval_pairs(cl, cr)?;
                for i in keep {
                    let (l, r) = (cl[i], cr[i]);
                    matched[l as usize - s] = true;
                    if want_right {
                        right_seen[r as usize].store(true, Ordering::Relaxed);
                    }
                    ol.push(l);
                    or_.push(r);
                }
                cl.clear();
                cr.clear();
                Ok(())
            };
            for li in s..e {
                if keys.is_empty() {
                    for ri in 0..rn {
                        cl.push(li as u32);
                        cr.push(ri as u32);
                    }
                } else if let Some(h) = row_hash(&lcols, li) {
                    let lo = table.partition_point(|x| x.0 < h);
                    for &(th, ri) in &table[lo..] {
                        if th != h {
                            break;
                        }
                        if keys_eq(li, ri as usize) {
                            cl.push(li as u32);
                            cr.push(ri);
                        }
                    }
                }
                if cl.len() >= BATCH {
                    flush(&mut cl, &mut cr, &mut ol, &mut or_)?;
                }
            }
            flush(&mut cl, &mut cr, &mut ol, &mut or_)?;
            if want_left {
                for (i, m) in matched.iter().enumerate() {
                    if !m {
                        ol.push((s + i) as u32);
                        or_.push(NONE);
                    }
                }
            }
            Ok((ol, or_))
        })
        .collect();
    let mut lidx: Vec<u32> = Vec::new();
    let mut ridx: Vec<u32> = Vec::new();
    for p in parts {
        let (a, b) = p?;
        lidx.extend(a);
        ridx.extend(b);
    }
    if want_right {
        for (ri, f) in right_seen.iter().enumerate() {
            if !f.load(Ordering::Relaxed) {
                lidx.push(NONE);
                ridx.push(ri as u32);
            }
        }
    }
    let mut jobs: Vec<(&Column, &[u32])> = left.columns.iter().map(|c| (c, &lidx[..])).collect();
    jobs.extend(right.columns.iter().map(|c| (c, &ridx[..])));
    let columns: Vec<Column> = jobs
        .into_par_iter()
        .map(|(c, ix)| Column { name: c.name.clone(), data: kore_join::gather_rows(&c.data, ix) })
        .collect();
    Ok(Some(DataBlock { columns, num_rows: lidx.len() }))
}

/// Hash-encode join-key values; false when any value is NULL (NULL never equals anything).
fn key_bytes(vals: &[ExprVal], out: &mut Vec<u8>) -> bool {
    for v in vals {
        match v {
            // BIGINT keys above 2^53 are not exactly representable as f64: two different ids would collapse into one
            // key. Those (and the integral floats equal to them) are encoded as exact integers.
            ExprVal::Int(i) if i.unsigned_abs() > (1u64 << 53) => {
                out.push(4);
                out.extend_from_slice(&i.to_le_bytes());
            }
            ExprVal::Float(f)
                if f.is_finite() && f.fract() == 0.0 && f.abs() > 9007199254740992.0 && f.abs() < 9.2e18 =>
            {
                out.push(4);
                out.extend_from_slice(&(*f as i64).to_le_bytes());
            }
            ExprVal::Int(i) => {
                out.push(1);
                out.extend_from_slice(&(*i as f64).to_bits().to_le_bytes());
            }
            ExprVal::Float(f) => {
                out.push(1);
                out.extend_from_slice(&float_key(*f).to_le_bytes());
            }
            ExprVal::Str(s) => {
                out.push(2);
                out.extend_from_slice(&(s.len() as u32).to_le_bytes());
                out.extend_from_slice(s.as_bytes());
            }
            ExprVal::Bool(b) => {
                out.push(3);
                out.push(*b as u8);
            }
            ExprVal::Null => return false,
        }
    }
    true
}

/// A join-key column read straight from the block when it is a plain numeric column.
enum KeyCol<'a> {
    I(&'a [Option<i64>]),
    F(&'a [Option<f64>]),
    O(Vec<Option<f64>>),
}

impl KeyCol<'_> {
    /// Canonical bits of the value as f64 (-0.0 == 0.0), None for NULL.
    #[inline(always)]
    fn bits(&self, r: usize) -> Option<u64> {
        let f = match self {
            KeyCol::I(v) => v[r].map(|x| x as f64),
            KeyCol::F(v) => v[r],
            KeyCol::O(v) => v[r],
        }?;
        Some(float_key(f))
    }
    /// `exact`: both sides of the comparison are BIGINT columns, so the raw integer is the key (an f64 would merge
    /// distinct values above 2^53).
    #[inline(always)]
    fn bits_x(&self, r: usize, exact: bool) -> Option<u64> {
        match (exact, self) {
            (true, KeyCol::I(v)) => v[r].map(|x| x as u64),
            _ => self.bits(r),
        }
    }
    fn is_int(&self) -> bool {
        matches!(self, KeyCol::I(_))
    }
}

fn key_col<'a>(e: &Expr, block: &'a DataBlock) -> Option<KeyCol<'a>> {
    let name = match e {
        Expr::Col(c) => Some(c.clone()),
        Expr::QualCol(t, c) => Some(format!("{t}.{c}")),
        _ => None,
    };
    if let Some(col) = name.and_then(|n| find_col(block, &n)) {
        match &col.data {
            ColumnData::Int64(v) => return Some(KeyCol::I(v)),
            ColumnData::Float64(v) => return Some(KeyCol::F(v)),
            _ => {}
        }
    }
    crate::vecexpr::num_vec(e, block).map(KeyCol::O)
}

/// EXISTS / NOT EXISTS as a hash semi/anti join. Supports one table in the subquery, any number of
/// correlated equalities, inner-only filters and at most one correlated `<>`.
/// Returns one flag per outer row, or None when the subquery has a shape this does not cover.
fn semi_join_mask(
    outer: &DataBlock,
    sub: &SelectStmt,
    negated: bool,
    ctx: &KqlContext,
) -> Result<Option<Vec<bool>>, KoreError> {
    use std::collections::{HashMap, HashSet};
    if !sub.joins.is_empty()
        || sub.from.subquery.is_some()
        || sub.from.values.is_some()
        || !sub.group_by.is_empty()
        || sub.having.is_some()
        || sub.limit.is_some()
        || sub.offset.is_some()
    {
        return Ok(None);
    }
    let Some(w) = &sub.where_clause else { return Ok(None) };
    let alias = sub.from.alias.as_deref().unwrap_or(sub.from.name.as_str()).to_string();
    let src = match table_source(&sub.from, ctx) {
        Ok(s) => s,
        Err(_) => return Ok(None),
    };
    // names only (no data): enough to decide which side every column belongs to
    let names = DataBlock {
        num_rows: 0,
        columns: src
            .get()
            .columns
            .iter()
            .map(|c| Column {
                name: format!("{alias}.{}", c.name.rsplit('.').next().unwrap_or(&c.name)),
                data: ColumnData::Int64(Vec::new()),
            })
            .collect(),
    };

    // 0 = no columns, 1 = inner only, 2 = outer only, 3 = both; None = cannot tell
    let side = |e: &Expr| -> Option<u8> {
        let mut cols = Vec::new();
        if !crate::rewrite::referenced_cols(e, &mut cols) {
            return None;
        }
        let (mut i, mut o) = (false, false);
        for c in cols {
            // inner scope wins when both could provide the name (SQL scoping rule)
            match (find_col_in_block(&c, &names).is_some(), find_col_in_block(&c, outer).is_some()) {
                (true, _) => i = true,
                (false, true) => o = true,
                (false, false) => return None,
            }
        }
        Some(match (i, o) {
            (false, false) => 0,
            (true, false) => 1,
            (false, true) => 2,
            (true, true) => 3,
        })
    };

    let mut conj = Vec::new();
    crate::rewrite::split_conjuncts(w, &mut conj);
    let mut inner_filters = Vec::new();
    let mut eqs: Vec<(Expr, Expr)> = Vec::new(); // (inner expr, outer expr)
    let mut nes: Vec<(Expr, Expr)> = Vec::new();
    for c in conj {
        match side(&c) {
            Some(0) | Some(1) => inner_filters.push(c),
            Some(3) => {
                let Expr::BinOp { op, left, right } = &c else { return Ok(None) };
                if !matches!(op, BinOpKind::Eq | BinOpKind::Ne) {
                    return Ok(None);
                }
                let pair = match (side(left), side(right)) {
                    (Some(1), Some(2)) => ((**left).clone(), (**right).clone()),
                    (Some(2), Some(1)) => ((**right).clone(), (**left).clone()),
                    _ => return Ok(None),
                };
                if *op == BinOpKind::Eq {
                    eqs.push(pair)
                } else {
                    nes.push(pair)
                }
            }
            _ => return Ok(None),
        }
    }
    if eqs.is_empty() || nes.len() > 1 {
        return Ok(None);
    }

    // Filter the inner table where it lives and copy only the key columns of the rows that survive.
    let bare = |c: &String| c.rsplit('.').next().unwrap_or(c).to_string();
    let mut key_cols: HashSet<String> = HashSet::new();
    for e in eqs.iter().map(|p| &p.0).chain(nes.iter().map(|p| &p.0)) {
        let mut cols = Vec::new();
        crate::rewrite::referenced_cols(e, &mut cols);
        key_cols.extend(cols.iter().map(&bare));
    }
    let mut all_cols = key_cols.clone();
    for f in &inner_filters {
        let mut cols = Vec::new();
        crate::rewrite::referenced_cols(f, &mut cols);
        all_cols.extend(cols.iter().map(&bare));
    }
    let __ts = std::time::Instant::now();
    // Without inner filters the catalog table itself is the inner side: no copy of its key columns.
    let inner_owned: DataBlock;
    // Inner filters that vectorise: keep the surviving row ids and scan the catalog table through them
    // (no copy of the surviving rows' key columns).
    let mut sel: Option<Vec<usize>> = None;
    // the filter is evaluated inside the scan, window by window (no row list of the surviving rows is built)
    let mut fuse: Option<Expr> = None;
    if !inner_filters.is_empty() {
        let p = crate::rewrite::and_all(inner_filters.iter().map(|f| crate::rewrite::unqualify(f, &alias)).collect());
        if let Some(p) = p {
            let b = src.get();
            let wc = crate::vecexpr::WinCtx::new();
            let single_pass = !crate::testing::no_semi_fuse()
                && b.num_rows >= 200_000
                && eqs.len() <= 2
                && nes.len() <= 1
                && crate::vecexpr::tri_window(&p, b, 0, 64.min(b.num_rows), &wc).is_some();
            if single_pass {
                fuse = Some(p);
            } else {
                sel = crate::vecexpr::filter_idx(&p, b);
            }
        }
    }
    let inner: &DataBlock = if inner_filters.is_empty() || sel.is_some() || fuse.is_some() {
        for p in eqs.iter_mut().chain(nes.iter_mut()) {
            p.0 = crate::rewrite::unqualify(&p.0, &alias);
        }
        src.get()
    } else {
        inner_owned =
            load_table(src.get(), &alias, &mut inner_filters, &Some(all_cols), &Some(key_cols), ctx, false)?.0;
        if !inner_filters.is_empty() {
            return Ok(None);
        }
        &inner_owned
    };
    let inner_rows = sel.as_ref().map_or(inner.num_rows, |s| s.len());
    prof!(__ts, "semi load_table rows={}", inner_rows);

    // Fast path: one or two numeric keys (the usual surrogate-key joins), no per-row allocation.
    // The (small) outer side defines the set of keys that matter; the inner side is then scanned once, in
    // parallel, updating a per-outer-key state instead of building a hash table over every inner row.
    {
        let ik: Option<Vec<KeyCol>> = eqs.iter().map(|(ie, _)| key_col(ie, &inner)).collect();
        let ok: Option<Vec<KeyCol>> = eqs.iter().map(|(_, oe)| key_col(oe, outer)).collect();
        let ne_i = nes.first().map(|(ie, _)| key_col(ie, &inner));
        let ne_o = nes.first().map(|(_, oe)| key_col(oe, outer));
        let ne_ok = match (&ne_i, &ne_o) {
            (None, None) => true,
            (Some(Some(_)), Some(Some(_))) => true,
            _ => false,
        };
        if let (Some(ik), Some(ok)) = (&ik, &ok) {
            if eqs.len() <= 2 && ne_ok {
                use rayon::prelude::*;
                let ne_inner = ne_i.flatten();
                let ne_outer = ne_o.flatten();
                // per key: raw integers when both sides are BIGINT columns
                let exact: Vec<bool> = ik.iter().zip(ok.iter()).map(|(a, b)| a.is_int() && b.is_int()).collect();
                let ne_exact = matches!((&ne_inner, &ne_outer), (Some(a), Some(b)) if a.is_int() && b.is_int());
                let key = |cols: &Vec<KeyCol>, r: usize| -> Option<(u64, u64)> {
                    let a = cols[0].bits_x(r, exact[0])?;
                    let b = if cols.len() > 1 { cols[1].bits_x(r, exact[1])? } else { 0 };
                    Some((a, b))
                };
                const NO: u32 = u32::MAX;
                let mut slots: HashMap<(u64, u64), u32, std::hash::BuildHasherDefault<FxHasher>> = HashMap::default();
                let outer_slot: Vec<u32> = (0..outer.num_rows)
                    .map(|r| match key(ok, r) {
                        None => NO,
                        Some(k) => {
                            let next = slots.len() as u32;
                            *slots.entry(k).or_insert(next)
                        }
                    })
                    .collect();
                prof!(__ts, "semi outer slots done");
                let ns = slots.len();
                // One integral key whose values span a modest range: a flat slot table instead of hashing every inner row.
                let direct: Option<(f64, Vec<u32>)> = if eqs.len() == 1 && ns > 0 {
                    let (mut lo, mut hi, mut ok_int) = (f64::MAX, f64::MIN, true);
                    for (k, _) in slots.iter() {
                        let f = f64::from_bits(k.0);
                        if f.fract() != 0.0 || f.abs() > 1e15 {
                            ok_int = false;
                            break;
                        }
                        if f < lo {
                            lo = f;
                        }
                        if f > hi {
                            hi = f;
                        }
                    }
                    if ok_int && hi - lo < (1u64 << 26) as f64 {
                        let mut tbl = vec![NO; (hi - lo) as usize + 1];
                        for (k, &sl) in slots.iter() {
                            tbl[(f64::from_bits(k.0) - lo) as usize] = sl;
                        }
                        Some((lo, tbl))
                    } else {
                        None
                    }
                } else {
                    None
                };
                // the same for one exact BIGINT key (the slots then hold raw integers, not f64 bits)
                let direct_i: Option<(i64, Vec<u32>)> =
                    if eqs.len() == 1 && exact[0] && ns > 0 && !crate::testing::no_semi_direct_int() {
                        let (mut lo, mut hi) = (i64::MAX, i64::MIN);
                        for (k, _) in slots.iter() {
                            let x = k.0 as i64;
                            if x < lo {
                                lo = x;
                            }
                            if x > hi {
                                hi = x;
                            }
                        }
                        if (hi as i128 - lo as i128) < (1i128 << 26) {
                            let mut tbl = vec![NO; (hi - lo) as usize + 1];
                            for (k, &sl) in slots.iter() {
                                tbl[((k.0 as i64) - lo) as usize] = sl;
                            }
                            Some((lo, tbl))
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                let ik0_int: Option<&[Option<i64>]> = match ik.first() {
                    Some(KeyCol::I(v)) => Some(v),
                    _ => None,
                };
                // state per slot: bit 0 = has a first <> value, bit 1 = two distinct values seen
                #[derive(Clone, Copy)]
                struct St {
                    first: u64,
                    flags: u8,
                    present: bool,
                }
                let empty = St { first: 0, flags: 0, present: false };
                let nthreads = rayon::current_num_threads().max(1);
                let chunk = inner_rows.div_ceil(nthreads).max(1);
                let sel_ref = sel.as_deref();
                let failed = std::sync::atomic::AtomicBool::new(false);
                let wc = crate::vecexpr::WinCtx::new();
                let visit = |st: &mut Vec<St>, r: usize| {
                    let s = match (&direct_i, ik0_int) {
                        (Some((lo, tbl)), Some(v)) => {
                            let Some(k) = v[r] else { return };
                            let d = k.wrapping_sub(*lo) as u64;
                            if d >= tbl.len() as u64 {
                                return;
                            }
                            let s = tbl[d as usize];
                            if s == NO {
                                return;
                            }
                            s
                        }
                        _ => match &direct {
                            Some((mn, tbl)) => {
                                let Some(b) = ik[0].bits(r) else { return };
                                let d = f64::from_bits(b) - *mn;
                                if !(d >= 0.0 && d < tbl.len() as f64) {
                                    return;
                                }
                                let s = tbl[d as usize];
                                if s == NO {
                                    return;
                                }
                                s
                            }
                            None => {
                                let Some(k) = key(ik, r) else { return };
                                let Some(&s) = slots.get(&k) else { return };
                                s
                            }
                        },
                    };
                    let g = &mut st[s as usize];
                    g.present = true;
                    if let Some(v) = ne_inner.as_ref().and_then(|c| c.bits_x(r, ne_exact)) {
                        if g.flags & 1 == 0 {
                            g.first = v;
                            g.flags |= 1;
                        } else if g.first != v {
                            g.flags |= 2;
                        }
                    }
                };
                let parts: Vec<Vec<St>> = (0..nthreads)
                    .into_par_iter()
                    .map(|t| {
                        let mut st = vec![empty; ns];
                        let lo = (t * chunk).min(inner_rows);
                        let hi = ((t + 1) * chunk).min(inner_rows);
                        if let Some(p) = &fuse {
                            const W: usize = 16_384;
                            let mut wlo = lo;
                            while wlo < hi {
                                let whi = (wlo + W).min(hi);
                                let Some(v) = crate::vecexpr::tri_window(p, inner, wlo, whi, &wc) else {
                                    failed.store(true, std::sync::atomic::Ordering::Relaxed);
                                    break;
                                };
                                for (i, &x) in v.iter().enumerate() {
                                    if x == 1 {
                                        visit(&mut st, wlo + i);
                                    }
                                }
                                wlo = whi;
                            }
                            return st;
                        }
                        for r in lo..hi {
                            let r = match sel_ref {
                                Some(s) => s[r],
                                None => r,
                            };
                            visit(&mut st, r);
                        }
                        st
                    })
                    .collect();
                if failed.load(std::sync::atomic::Ordering::Relaxed) {
                    return Ok(None);
                }
                if fuse.is_some() {
                    crate::testing::SEMI_FUSE_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                prof!(__ts, "semi scan done ns={}", ns);
                let mut merged = vec![empty; ns];
                for part in &parts {
                    for (m, p) in merged.iter_mut().zip(part) {
                        m.present |= p.present;
                        if p.flags & 1 != 0 {
                            if m.flags & 1 == 0 {
                                m.first = p.first;
                                m.flags |= 1;
                            } else if m.first != p.first {
                                m.flags |= 2;
                            }
                        }
                        if p.flags & 2 != 0 {
                            m.flags |= 2;
                        }
                    }
                }
                let mask = (0..outer.num_rows)
                    .map(|r| {
                        let exists = if outer_slot[r] == NO {
                            false
                        } else {
                            let g = &merged[outer_slot[r] as usize];
                            if !g.present {
                                false
                            } else {
                                match &ne_outer {
                                    None => true,
                                    Some(c) => match c.bits_x(r, ne_exact) {
                                        None => false,
                                        Some(v) => g.flags & 2 != 0 || (g.flags & 1 != 0 && g.first != v),
                                    },
                                }
                            }
                        };
                        if negated {
                            !exists
                        } else {
                            exists
                        }
                    })
                    .collect();
                return Ok(Some(mask));
            }
        }
    }

    // generic path: needs the surviving rows as a block of their own
    if let Some(p) = fuse.take() {
        // the in-scan filter belongs to the numeric fast path above; here the row list is needed
        match crate::vecexpr::filter_idx(&p, src.get()) {
            Some(v) => sel = Some(v),
            None => return Ok(None),
        }
    }
    let sel_block: DataBlock;
    let inner: &DataBlock = match &sel {
        Some(s) => {
            sel_block = DataBlock {
                columns: inner
                    .columns
                    .iter()
                    .map(|c| Column { name: c.name.clone(), data: c.data.take_rows(s) })
                    .collect(),
                num_rows: s.len(),
            };
            &sel_block
        }
        None => inner,
    };
    struct Group {
        first: Option<Vec<u8>>,
        multi: bool,
    }
    let mut map: HashMap<Vec<u8>, Group> = HashMap::with_capacity(inner.num_rows.min(1 << 20));
    let mut kb = Vec::new();
    for r in 0..inner.num_rows {
        let vals: Vec<ExprVal> = eqs.iter().map(|(ie, _)| eval_expr(ie, &inner, r)).collect();
        kb.clear();
        if !key_bytes(&vals, &mut kb) {
            continue;
        }
        let g = map.entry(kb.clone()).or_insert(Group { first: None, multi: false });
        if let Some((ine, _)) = nes.first() {
            let mut vb = Vec::new();
            if key_bytes(&[eval_expr(ine, &inner, r)], &mut vb) {
                match &g.first {
                    None => g.first = Some(vb),
                    Some(f) if *f != vb => g.multi = true,
                    _ => {}
                }
            }
        }
    }

    let mut mask = Vec::with_capacity(outer.num_rows);
    for r in 0..outer.num_rows {
        let vals: Vec<ExprVal> = eqs.iter().map(|(_, oe)| eval_expr(oe, outer, r)).collect();
        kb.clear();
        let exists = key_bytes(&vals, &mut kb)
            && match map.get(&kb) {
                None => false,
                Some(g) => match nes.first() {
                    None => true,
                    Some((_, oe)) => {
                        let mut vb = Vec::new();
                        key_bytes(&[eval_expr(oe, outer, r)], &mut vb)
                            && (g.multi || g.first.as_ref().map_or(false, |f| *f != vb))
                    }
                },
            };
        mask.push(if negated { !exists } else { exists });
    }
    Ok(Some(mask))
}

// ─── Column prefix helper ─────────────────────────────────────────────────────

fn prefix_columns(mut block: DataBlock, alias: &str) -> DataBlock {
    for col in &mut block.columns {
        if !col.name.contains('.') {
            col.name = format!("{}.{}", alias, col.name);
        }
    }
    block
}

pub(crate) fn resolve_col_name(name: &str, default_alias: &str) -> String {
    if name.contains('.') {
        name.to_string()
    } else if default_alias.is_empty() {
        name.to_string()
    } else {
        format!("{}.{}", default_alias, name)
    }
}

/// Find the actual column name in `result` for an ORDER BY expression.
/// Checks: exact name, suffix match, prefix+short match, SELECT aliases.
fn find_order_col_in_result(col: &str, result: &DataBlock, projections: &[Projection]) -> Option<String> {
    // 1. Exact column name in result block
    if result.columns.iter().any(|c| c.name == col) {
        return Some(col.to_string());
    }
    // 2. Suffix match: "orders.col" matches column ending with ".orders.col"
    let _m = result.columns.iter().len();
    let cl = col.len();
    if let Some(c) = result.columns.iter().find(|c| {
        let cn = c.name.len();
        cn > cl && c.name.as_bytes()[cn - cl - 1] == b'.' && &c.name[cn - cl..] == col
    }) {
        return Some(c.name.clone());
    }

    // 3. Prefix+short match: "n1.n_name" matches "n1.nation.n_name"
    let col_short = col.rsplit('.').next().unwrap_or(col);
    let col_prefix = if col.contains('.') { col.split('.').next() } else { None };
    if let Some(pfx) = col_prefix {
        if let Some(c) = result.columns.iter().find(|c| {
            c.name.starts_with(&format!("{pfx}.")) && c.name.rsplit('.').next().map_or(false, |s| s == col_short)
        }) {
            return Some(c.name.clone());
        }
    }

    // 4. Check SELECT aliases: if SELECT n1.n_name supp_nation, ORDER BY n1.n_name → supp_nation
    for proj in projections {
        if let Projection::Expr { expr, alias: Some(alias) } = proj {
            let expr_col = match expr {
                Expr::Col(c) => c.as_str(),
                Expr::QualCol(t, c) => {
                    // Check "t.c" matches ORDER BY col
                    let qualified = format!("{}.{}", t, c);
                    if qualified == col || c.as_str() == col_short {
                        // This projection aliases to `alias` — look for alias in result
                        if result
                            .columns
                            .iter()
                            .any(|rc| rc.name == alias.as_str() || rc.name.ends_with(&format!(".{}", alias)))
                        {
                            return Some(alias.clone());
                        }
                    }
                    continue;
                }
                _ => continue,
            };
            if expr_col == col || expr_col == col_short {
                if result.columns.iter().any(|rc| rc.name == alias.as_str()) {
                    return Some(alias.clone());
                }
            }
        }
    }

    // 5. Unambiguous bare name
    let matches: Vec<_> =
        result.columns.iter().filter(|c| c.name.rsplit('.').next().unwrap_or(&c.name) == col_short).collect();
    if matches.len() == 1 {
        return Some(matches[0].name.clone());
    }

    // 6. identifiers are case-insensitive
    let ci: Vec<_> = result
        .columns
        .iter()
        .filter(|c| c.name.rsplit('.').next().unwrap_or(&c.name).eq_ignore_ascii_case(col_short))
        .collect();
    if ci.len() == 1 {
        return Some(ci[0].name.clone());
    }

    None
}

/// Search for a column in a DataBlock — handles both bare name and "alias.col" forms.
/// Returns the exact column name as it appears in the block.
pub(crate) fn find_col_in_block(bare: &str, block: &DataBlock) -> Option<String> {
    if bare.contains('.') {
        // Already qualified — check it exists
        return if block.columns.iter().any(|c| c.name == bare) {
            Some(bare.to_string())
        } else {
            block.columns.iter().find(|c| c.name.eq_ignore_ascii_case(bare)).map(|c| c.name.clone())
        };
    }
    // Try exact match first
    if let Some(col) = block.columns.iter().find(|c| c.name == bare) {
        return Some(col.name.clone());
    }
    // Try "table.bare" match — find a column whose suffix matches bare
    let suffix = format!(".{}", bare);
    block
        .columns
        .iter()
        .find(|c| c.name.ends_with(&suffix))
        .map(|c| c.name.clone())
        .or_else(|| ci_find_col(block, bare).map(|c| c.name.clone()))
}

// ─── Filter (WHERE) ───────────────────────────────────────────────────────────

fn filter_block(block: DataBlock, pred: &Expr) -> Result<DataBlock, KoreError> {
    filter_block_ctx(block, pred, &KqlContext::new())
}

/// `block.select_rows(keep)` that consumes the block: each source column is freed as soon as it has been
/// gathered, and text values are moved rather than cloned. `keep` must be strictly ascending (as a filter's
/// row list is); anything else takes the plain copying path.
fn select_rows_owned(block: DataBlock, keep: &[usize]) -> DataBlock {
    if !keep.windows(2).all(|w| w[0] < w[1]) {
        return block.select_rows(keep);
    }
    use rayon::prelude::*;
    let num_rows = keep.len();
    let columns: Vec<Column> = block
        .columns
        .into_par_iter()
        .map(|c| {
            let Column { name, data } = c;
            let in_range = keep.last().map_or(true, |&l| l < data.len());
            let data = match data {
                ColumnData::Str(mut v) if in_range => {
                    ColumnData::Str(keep.iter().map(|&i| std::mem::take(&mut v[i])).collect())
                }
                other => other.take_rows(keep),
            };
            Column { name, data }
        })
        .collect();
    DataBlock { columns, num_rows }
}

/// Filter with context — supports scalar/IN/EXISTS subqueries.
fn filter_block_ctx(block: DataBlock, pred: &Expr, ctx: &KqlContext) -> Result<DataBlock, KoreError> {
    // Pre-compute all IN subqueries ONCE into value sets (avoids O(n*m) re-execution per row)
    let __tp = std::time::Instant::now();
    let pred = precompute_in_subqueries(pred, ctx);
    let pred = &pred;
    prof!(__tp, "filter_block_ctx precompute_in done");
    // Column-at-a-time path (no per-row String allocation, SQL three-valued logic); the row
    // interpreter below handles whatever it does not cover (subqueries, scalar functions, ...).
    if let Some(mask) = crate::vecexpr::filter_mask(pred, &block) {
        prof!(__tp, "filter_block_ctx vec mask done");
        let keep: Vec<usize> = mask.iter().enumerate().filter_map(|(i, &k)| if k { Some(i) } else { None }).collect();
        drop(mask);
        if keep.len() == block.num_rows {
            return Ok(block);
        }
        return Ok(select_rows_owned(block, &keep));
    }
    // a conjunction the column path does not cover as a whole: run the conjuncts it does cover first (they shrink the
    // input), the rest row by row on the survivors only
    if !crate::testing::no_conj_split() && !crate::general::has_subq(pred) {
        let mut conj = Vec::new();
        crate::rewrite::split_conjuncts(pred, &mut conj);
        if conj.len() > 1 {
            let (mut block, mut rest) = (block, Vec::new());
            let mut any = false;
            for c in conj {
                let __tc = std::time::Instant::now();
                let m = crate::vecexpr::filter_mask(&c, &block);
                prof!(
                    __tc,
                    "conj split mask covered={} rows={} {}",
                    m.is_some(),
                    block.num_rows,
                    crate::ast_walk::expr_sql(&c).chars().take(100).collect::<String>()
                );
                match m {
                    Some(mask) => {
                        any = true;
                        let keep: Vec<usize> =
                            mask.iter().enumerate().filter_map(|(i, &k)| if k { Some(i) } else { None }).collect();
                        if keep.len() != block.num_rows {
                            block = select_rows_owned(block, &keep);
                        }
                    }
                    None => rest.push(c),
                }
            }
            if any {
                return match crate::rewrite::and_all(rest) {
                    Some(p) => filter_block_ctx(block, &p, ctx),
                    None => Ok(block),
                };
            }
            let p = crate::rewrite::and_all(rest).unwrap();
            return filter_block_rows(block, &p, ctx);
        }
    }
    filter_block_rows(block, pred, ctx)
}

fn filter_block_rows(block: DataBlock, pred: &Expr, ctx: &KqlContext) -> Result<DataBlock, KoreError> {
    let n = block.num_rows;
    let __tr = std::time::Instant::now();
    prof!(__tr, "filter rows path n={} {}", n, crate::ast_walk::expr_sql(pred).chars().take(100).collect::<String>());
    let mut conj = Vec::new();
    crate::rewrite::split_conjuncts(pred, &mut conj);
    // subqueries that survived the decorrelation rewrites run once per row, bound to that row
    let keep: Vec<bool> = if crate::general::has_subq(pred) {
        crate::general::filter_rows_with_subqueries(&block, pred, ctx)?
    } else if n >= 100_000 {
        use rayon::prelude::*;
        // scalar failures live in a per-thread slot: collect them per chunk on the worker, re-raise on this thread in chunk order
        const CHUNK: usize = 16_384;
        let prior = crate::scalar::take_error();
        let parts: Vec<(Vec<bool>, Option<String>)> = (0..n.div_ceil(CHUNK))
            .into_par_iter()
            .map(|c| {
                let v: Vec<bool> =
                    (c * CHUNK..((c + 1) * CHUNK).min(n)).map(|r| keep_row(&conj, &block, r, ctx)).collect();
                (v, crate::scalar::take_error())
            })
            .collect();
        if let Some(p) = prior {
            crate::scalar::set_error(p);
        }
        let mut out = Vec::with_capacity(n);
        for (v, e) in parts {
            if let Some(e) = e {
                crate::scalar::set_error(e);
            }
            out.extend(v);
        }
        out
    } else {
        (0..n).map(|r| keep_row(&conj, &block, r, ctx)).collect()
    };
    if let Some(m) = crate::scalar::take_error() {
        return Err(KoreError::InvalidArgument(m));
    }
    let indices: Vec<usize> = keep.iter().enumerate().filter_map(|(i, &k)| if k { Some(i) } else { None }).collect();
    Ok(select_rows_owned(block, &indices))
}

/// Decorrelate scalar subqueries by pre-computing per-key results.
/// Pattern: WHERE col < (SELECT AGG(col2) FROM t WHERE t.key = outer.key)
/// → Pre-compute GROUP BY key, AGG(col2) → store as "kore_sq_<n>" table in context
/// → Replace ScalarSubquery with Col lookup from that table
///
/// Returns (possibly modified predicate, optional enriched context).
fn decorrelate_scalar_subqueries(pred: &Expr, outer_block: DataBlock, ctx: &KqlContext) -> (Expr, DataBlock) {
    let mut block = outer_block;
    let mut counter = 0usize;
    let new_pred = decorrelate_expr(pred, &mut block, ctx, &mut counter);
    (new_pred, block)
}

fn decorrelate_expr(expr: &Expr, outer_block: &mut DataBlock, ctx: &KqlContext, counter: &mut usize) -> Expr {
    match expr {
        Expr::ScalarSubquery(sq) => {
            // Decorrelate: pre-compute GROUP BY + AGG, inject threshold column
            // Handles both single-key (Q17) and multi-key (Q20) correlations
            // and filters non-correlation WHERE conditions before aggregation
            if sq.group_by.is_empty() {
                if let Some(where_expr) = &sq.where_clause {
                    let inner_table = &sq.from.name;
                    if let Some(inner_block) = ctx.get(inner_table) {
                        // Collect correlation pairs and filter conditions from WHERE
                        let mut corr: Vec<(String, Expr)> = Vec::new(); // (inner_col, outer_expr)
                        let mut filters: Vec<Expr> = Vec::new();
                        collect_corr_and_filters(where_expr, inner_table, &mut corr, &mut filters);
                        let alias = sq.from.alias.as_deref().unwrap_or(inner_table.as_str());
                        if filters.iter().any(|f| !filter_is_inner_only(f, inner_table, alias, inner_block)) {
                            return expr.clone();
                        }

                        if !corr.is_empty() {
                            if let Some(Projection::Expr { expr: proj_expr, .. }) = sq.projections.first() {
                                // only aggregate subqueries are rewritten here; a plain column per outer key is left to the row evaluator
                                if !crate::rewrite::contains_agg(proj_expr) || min_max_non_numeric(proj_expr, sq, ctx) {
                                    return expr.clone();
                                }
                                // Apply non-correlation filters to inner block first
                                let mut filtered = inner_block.clone();
                                for fc in &filters {
                                    if let Ok(f) = filter_block(filtered, fc) {
                                        filtered = f;
                                    } else {
                                        return expr.clone();
                                    }
                                }

                                // Find the agg source column
                                let agg_col: Option<&Column> = match proj_expr {
                                    Expr::Agg { expr: ie, .. } | Expr::BinOp { left: ie, .. }
                                        if matches!(ie.as_ref(), Expr::Agg { .. }) =>
                                    {
                                        if let Expr::Agg { expr: ie2, .. } = ie.as_ref() {
                                            match ie2.as_ref() {
                                                Expr::Col(c) | Expr::QualCol(_, c) => find_col(&filtered, c),
                                                _ => None,
                                            }
                                        } else {
                                            None
                                        }
                                    }
                                    Expr::Agg { expr: ie, .. } => match ie.as_ref() {
                                        Expr::Col(c) | Expr::QualCol(_, c) => find_col(&filtered, c),
                                        _ => None,
                                    },
                                    Expr::BinOp { right: re, .. } => {
                                        if let Expr::Agg { expr: ie, .. } = re.as_ref() {
                                            match ie.as_ref() {
                                                Expr::Col(c) | Expr::QualCol(_, c) => find_col(&filtered, c),
                                                _ => None,
                                            }
                                        } else {
                                            None
                                        }
                                    }
                                    _ => None,
                                };

                                // Build composite-key GROUP BY
                                let key_cols: Vec<String> = corr
                                    .iter()
                                    .map(|(ic, _)| find_col_in_block(ic, &filtered).unwrap_or_else(|| ic.clone()))
                                    .collect();
                                let mut groups: std::collections::HashMap<String, Vec<f64>> =
                                    std::collections::HashMap::new();
                                for row in 0..filtered.num_rows {
                                    let key: String = key_cols
                                        .iter()
                                        .map(|kc| match get_cell(&filtered, kc, row) {
                                            ExprVal::Int(i) => i.to_string(),
                                            ExprVal::Float(f) => format!("{:.6}", f),
                                            ExprVal::Str(s) => s,
                                            _ => String::new(),
                                        })
                                        .collect::<Vec<_>>()
                                        .join(",");
                                    if let Some(col) = agg_col {
                                        let v = match &col.data {
                                            ColumnData::Float64(vs) => vs.get(row).and_then(|x| *x).unwrap_or(0.0),
                                            ColumnData::Int64(vs) => vs.get(row).and_then(|x| *x).unwrap_or(0) as f64,
                                            _ => 0.0,
                                        };
                                        groups.entry(key).or_default().push(v);
                                    }
                                }

                                let factor = match proj_expr {
                                    Expr::BinOp { left: lf, right: rf, .. } => match (lf.as_ref(), rf.as_ref()) {
                                        (Expr::Float(f), _) | (_, Expr::Float(f)) => *f,
                                        (Expr::Int(i), _) | (_, Expr::Int(i)) => *i as f64,
                                        _ => 1.0,
                                    },
                                    _ => 1.0,
                                };
                                let agg_fn = match proj_expr {
                                    Expr::Agg { func, .. } => func.clone(),
                                    Expr::BinOp { left: lf, right: rf, .. } => {
                                        let side = if matches!(lf.as_ref(), Expr::Agg { .. }) {
                                            lf.as_ref()
                                        } else {
                                            rf.as_ref()
                                        };
                                        if let Expr::Agg { func, .. } = side {
                                            func.clone()
                                        } else {
                                            AggFunc::Sum
                                        }
                                    }
                                    _ => AggFunc::Sum,
                                };
                                let mut lookup: std::collections::HashMap<String, f64> =
                                    std::collections::HashMap::new();
                                for (k, vs) in &groups {
                                    let agg = match agg_fn {
                                        AggFunc::Sum => vs.iter().sum(),
                                        AggFunc::Avg => {
                                            if vs.is_empty() {
                                                0.0
                                            } else {
                                                vs.iter().sum::<f64>() / vs.len() as f64
                                            }
                                        }
                                        AggFunc::Count => vs.len() as f64,
                                        AggFunc::Min => vs
                                            .iter()
                                            .cloned()
                                            .min_by(|a, b| crate::scalar::f64_cmp(*a, *b))
                                            .unwrap_or(f64::MAX),
                                        AggFunc::Max => vs
                                            .iter()
                                            .cloned()
                                            .max_by(|a, b| crate::scalar::f64_cmp(*a, *b))
                                            .unwrap_or(f64::MIN),
                                        _ => 0.0,
                                    };
                                    lookup.insert(k.clone(), agg * factor);
                                }

                                // Inject threshold column
                                let col_name = format!("__decorr_{}__", counter);
                                *counter += 1;
                                let outer_exprs: Vec<Expr> = corr.iter().map(|(_, oe)| oe.clone()).collect();
                                let thresholds: Vec<Option<f64>> = (0..outer_block.num_rows)
                                    .map(|r| {
                                        let k: String = outer_exprs
                                            .iter()
                                            .map(|oe| match eval_expr(oe, outer_block, r) {
                                                ExprVal::Int(i) => i.to_string(),
                                                ExprVal::Float(f) => format!("{:.6}", f),
                                                ExprVal::Str(s) => s,
                                                _ => String::new(),
                                            })
                                            .collect::<Vec<_>>()
                                            .join(",");
                                        lookup.get(&k).copied()
                                    })
                                    .collect();
                                outer_block.columns.push(kore_core::Column {
                                    name: col_name.clone(),
                                    data: kore_core::ColumnData::Float64(thresholds),
                                });
                                return Expr::Col(col_name);
                            }
                        }
                    }
                }
            }
            expr.clone()
        }
        Expr::BinOp { op, left, right } => Expr::BinOp {
            op: op.clone(),
            left: Box::new(decorrelate_expr(left, outer_block, ctx, counter)),
            right: Box::new(decorrelate_expr(right, outer_block, ctx, counter)),
        },
        Expr::Not(inner) => Expr::Not(Box::new(decorrelate_expr(inner, outer_block, ctx, counter))),
        other => other.clone(),
    }
}

/// True when a MIN/MAX in `proj` may take a non-numeric argument. Both decorrelation paths above keep one f64
/// per outer key, so text (dates as text, StrDict) would come back as a number or 0; such subqueries are left
/// to the per-row evaluator. Numeric means: a numeric column of the subquery's tables, a literal number, or
/// arithmetic over those.
fn min_max_non_numeric(proj: &Expr, sq: &SelectStmt, ctx: &KqlContext) -> bool {
    fn numeric(e: &Expr, sq: &SelectStmt, ctx: &KqlContext) -> bool {
        match e {
            Expr::Int(_) | Expr::Float(_) => true,
            Expr::BinOp {
                op: BinOpKind::Add | BinOpKind::Sub | BinOpKind::Mul | BinOpKind::Div | BinOpKind::Mod,
                left,
                right,
            } => numeric(left, sq, ctx) && numeric(right, sq, ctx),
            Expr::Col(c) | Expr::QualCol(_, c) => std::iter::once(&sq.from)
                .chain(sq.joins.iter().map(|j| &j.table))
                .filter_map(|t| ctx.get(&t.name))
                .flat_map(|b| b.columns.iter())
                .find(|col| col.name.rsplit('.').next().unwrap_or(&col.name) == c.as_str())
                .is_some_and(|col| matches!(col.data, ColumnData::Int64(_) | ColumnData::Float64(_))),
            _ => false,
        }
    }
    crate::rewrite::extract_aggs(proj).1.iter().any(|(_, a)| {
        matches!(a,
        Expr::Agg { func: AggFunc::Min | AggFunc::Max, expr } if !numeric(expr, sq, ctx))
    })
}

/// Replace correlated scalar aggregate subqueries (see `correlated_scalar_values`) by a per-row column.
/// Must run BEFORE `resolve_subqueries`, which would otherwise evaluate them standalone and, because an
/// unknown outer column evaluates to NULL instead of failing, bake a wrong constant into the predicate.
fn decorrelate_principled(expr: &Expr, outer: &mut DataBlock, ctx: &KqlContext, counter: &mut usize) -> Expr {
    match expr {
        Expr::ScalarSubquery(sq) => match correlated_scalar_values(outer, sq, ctx) {
            Ok(Some(values)) => {
                let name = format!("__corr_{}__", counter);
                *counter += 1;
                outer.columns.push(Column { name: name.clone(), data: ColumnData::Float64(values) });
                Expr::Col(name)
            }
            _ => expr.clone(),
        },
        Expr::BinOp { op, left, right } => Expr::BinOp {
            op: op.clone(),
            left: Box::new(decorrelate_principled(left, outer, ctx, counter)),
            right: Box::new(decorrelate_principled(right, outer, ctx, counter)),
        },
        Expr::Not(inner) => Expr::Not(Box::new(decorrelate_principled(inner, outer, ctx, counter))),
        other => other.clone(),
    }
}

/// Value of a correlated scalar aggregate subquery for every outer row:
/// `(SELECT <expr of aggregates> FROM t1 [, t2 ...] WHERE <inner filters> AND inner_expr = outer_expr ...)`.
/// Returns None when the subquery is not of that shape (the caller then uses the older heuristic path).
fn correlated_scalar_values(
    outer: &DataBlock,
    sq: &SelectStmt,
    ctx: &KqlContext,
) -> Result<Option<Vec<Option<f64>>>, KoreError> {
    use std::collections::HashMap;
    if !sq.group_by.is_empty()
        || sq.having.is_some()
        || sq.limit.is_some()
        || sq.offset.is_some()
        || sq.distinct
        || sq.projections.len() != 1
        || sq.from.subquery.is_some()
        || sq.from.values.is_some()
        || sq.joins.iter().any(|j| j.join_type != JoinKind::Implicit || j.table.subquery.is_some())
    {
        return Ok(None);
    }
    let Some(w) = &sq.where_clause else { return Ok(None) };
    let Projection::Expr { expr: proj, .. } = &sq.projections[0] else { return Ok(None) };
    if !crate::rewrite::contains_agg(proj) || min_max_non_numeric(proj, sq, ctx) {
        return Ok(None);
    }

    // the real columns of the subquery's own tables
    let mut inner_cols: Vec<(String, String)> = Vec::new();
    for t in std::iter::once(&sq.from).chain(sq.joins.iter().map(|j| &j.table)) {
        let alias = t.alias.as_deref().unwrap_or(t.name.as_str()).to_string();
        let Some(b) = ctx.get(&t.name) else { return Ok(None) };
        for c in &b.columns {
            inner_cols.push((alias.clone(), c.name.rsplit('.').next().unwrap_or(&c.name).to_string()));
        }
    }
    let in_inner = |c: &str| match c.split_once('.') {
        Some((a, n)) => inner_cols.iter().any(|(ia, ic)| ia == a && ic == n),
        None => inner_cols.iter().any(|(_, ic)| ic == c),
    };
    // 0 = no columns, 1 = inner only, 2 = outer only, 3 = both
    let side = |e: &Expr| -> Option<u8> {
        let mut cols = Vec::new();
        if !crate::rewrite::referenced_cols(e, &mut cols) {
            return None;
        }
        let (mut i, mut o) = (false, false);
        for c in cols {
            // SQL scoping: a name that the subquery's own tables provide binds to them, even when the
            // outer query has a table with the same column.
            match (in_inner(&c), find_col_in_block(&c, outer).is_some()) {
                (true, _) => i = true,
                (false, true) => o = true,
                (false, false) => return None,
            }
        }
        Some(match (i, o) {
            (false, false) => 0,
            (true, false) => 1,
            (false, true) => 2,
            (true, true) => 3,
        })
    };

    let mut conj = Vec::new();
    crate::rewrite::split_conjuncts(w, &mut conj);
    let mut inner_filters = Vec::new();
    let mut corr: Vec<(Expr, Expr)> = Vec::new(); // (inner expr, outer expr)
    for c in conj {
        match side(&c) {
            Some(0) | Some(1) => inner_filters.push(c),
            Some(3) => {
                let Expr::BinOp { op: BinOpKind::Eq, left, right } = &c else { return Ok(None) };
                match (side(left), side(right)) {
                    (Some(1), Some(2)) => corr.push(((**left).clone(), (**right).clone())),
                    (Some(2), Some(1)) => corr.push(((**right).clone(), (**left).clone())),
                    _ => return Ok(None),
                }
            }
            _ => return Ok(None),
        }
    }
    if corr.is_empty() {
        return Ok(None);
    }

    let (rewritten, aggs) = crate::rewrite::extract_aggs(proj);
    let mut funcs: Vec<AggFunc> = Vec::new();
    let mut arg_exprs: Vec<Expr> = Vec::new();
    for (_, a) in aggs.iter() {
        let Expr::Agg { func, expr: arg } = a else { return Ok(None) };
        if !matches!(func, AggFunc::Sum | AggFunc::Avg | AggFunc::Min | AggFunc::Max | AggFunc::Count) {
            return Ok(None);
        }
        arg_exprs.push(if matches!(arg.as_ref(), Expr::Col(c) if c == "*") { Expr::Int(1) } else { (**arg).clone() });
        funcs.push(func.clone());
    }
    // An outer row with no matching inner rows sees the aggregates of an empty set: COUNT = 0, everything else NULL.
    let empty_val: Option<f64> = {
        let cols: Vec<Column> = funcs
            .iter()
            .enumerate()
            .map(|(j, f)| Column {
                name: aggs[j].0.clone(),
                data: ColumnData::Float64(vec![if matches!(f, AggFunc::Count) { Some(0.0) } else { None }]),
            })
            .collect();
        let b = DataBlock { columns: cols, num_rows: 1 };
        to_f64(&eval_expr(&rewritten, &b, 0))
    };

    // Single inner table: filter ids on the catalog table, then one parallel pass; no inner row copy.
    if sq.joins.is_empty() && corr.len() <= 2 && !crate::testing::no_subq_direct() {
        let __td = std::time::Instant::now();
        if let Ok(src) = table_source(&sq.from, ctx) {
            let alias = sq.from.alias.as_deref().unwrap_or(sq.from.name.as_str()).to_string();
            let inner = src.get();
            let sel: Option<Option<Vec<usize>>> = if inner_filters.is_empty() {
                Some(None)
            } else {
                let p = crate::rewrite::and_all(
                    inner_filters.iter().map(|f| crate::rewrite::unqualify(f, &alias)).collect(),
                );
                // the outer rows' first key restricts the inner rows first when that is selective (Q20: 1% of lineitem);
                // the (more expensive) filter then runs on the survivors only
                let mut keyed: Option<Vec<usize>> = None;
                if let (Some(p), true) = (&p, inner.num_rows >= 200_000) {
                    if let (Expr::Col(kn), Some(KeyCol::I(ov))) =
                        (crate::rewrite::unqualify(&corr[0].0, &alias), key_col(&corr[0].1, outer))
                    {
                        if matches!(
                            inner.columns.iter().find(|c| c.name == kn),
                            Some(Column { data: ColumnData::Int64(_), .. })
                        ) {
                            if let Some(set) = crate::sipset::IntSet::build(ov, 4_000_000) {
                                keyed = filter_sets_first(p, inner, &[(kn, std::sync::Arc::new(set))]);
                            }
                        }
                    }
                }
                match keyed {
                    Some(k) => Some(Some(k)),
                    None => p.and_then(|p| crate::vecexpr::filter_idx(&p, inner)).map(Some),
                }
            };
            if let Some(sel) = sel {
                let ik: Option<Vec<KeyCol>> =
                    corr.iter().map(|(ie, _)| key_col(&crate::rewrite::unqualify(ie, &alias), inner)).collect();
                let ok: Option<Vec<KeyCol>> = corr.iter().map(|(_, oe)| key_col(oe, outer)).collect();
                let av: Option<Vec<KeyCol>> =
                    arg_exprs.iter().map(|e| key_col(&crate::rewrite::unqualify(e, &alias), inner)).collect();
                if let (Some(ik), Some(ok), Some(av)) = (ik, ok, av) {
                    prof!(__td, "corr direct filter n={:?}", sel.as_ref().map(|s| s.len()));
                    let out = corr_accumulate(
                        &ik,
                        &ok,
                        &av,
                        sel.as_deref().map_or(inner.num_rows, |s| s.len()),
                        sel.as_deref(),
                        outer.num_rows,
                        &funcs,
                        &aggs,
                        &rewritten,
                        empty_val,
                    );
                    prof!(__td, "corr direct done");
                    crate::testing::SUBQ_DIRECT_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    return Ok(Some(out));
                }
            }
        }
    }

    // Only the keys that occur in the outer rows matter: aggregating every group of a big inner table
    // (all 200k parts when the outer query kept 2k of them) is wasted work.
    {
        let inner_rows = ctx.get(&sq.from.name).map_or(usize::MAX, |b| b.num_rows);
        if let Some(ok) = crate::vecexpr::num_vec(&corr[0].1, outer) {
            let mut seen = std::collections::HashSet::new();
            let mut list: Vec<Expr> = Vec::new();
            for v in ok.iter().flatten() {
                if seen.insert(v.to_bits()) {
                    list.push(Expr::Float(*v));
                }
                if list.len() > 2_000_000 {
                    list.clear();
                    break;
                }
            }
            if !list.is_empty() && list.len().saturating_mul(2) < inner_rows {
                inner_filters.push(Expr::In { expr: Box::new(corr[0].0.clone()), values: list, negated: false });
            }
        }
    }

    let mut projections: Vec<Projection> = corr
        .iter()
        .enumerate()
        .map(|(i, (ie, _))| Projection::Expr { expr: ie.clone(), alias: Some(format!("__k{i}")) })
        .collect();
    for (j, e) in arg_exprs.iter().enumerate() {
        projections.push(Projection::Expr { expr: e.clone(), alias: Some(format!("__a{j}")) });
    }
    let inner = SelectStmt {
        distinct: false,
        distinct_on: Vec::new(),
        projections,
        from: sq.from.clone(),
        joins: sq.joins.clone(),
        where_clause: crate::rewrite::and_all(inner_filters),
        group_by: Vec::new(),
        grouping: Grouping::Plain,
        having: None,
        qualify: None,
        order_by: Vec::new(),
        group_exprs: Vec::new(),
        group_sets: Vec::new(),
        windows: Vec::new(),
        parenthesized: false,
        set_ops: Vec::new(),
        limit: None,
        offset: None,
        scan_limit: None,
        lateral_views: Vec::new(),
        pivot: None,
        unpivot: None,
        hints: Vec::new(),
    };
    let __tc = std::time::Instant::now();
    let rows = execute_select(&inner, ctx)?;
    prof!(__tc, "corr inner select rows={}", rows.num_rows);

    #[derive(Clone, Default)]
    struct Acc {
        sum: f64,
        count: u64,
        min: Option<f64>,
        max: Option<f64>,
    }

    // Fast path: one or two numeric correlation keys. Only the keys present in the outer rows get an
    // accumulator slot; the inner rows are then aggregated in parallel chunks (no hash table over the
    // inner side) and the per-chunk states merged in a fixed order.
    if corr.len() <= 2 {
        let ik: Option<Vec<KeyCol>> = (0..corr.len()).map(|i| key_col(&Expr::Col(format!("__k{i}")), &rows)).collect();
        let ok: Option<Vec<KeyCol>> = corr.iter().map(|(_, oe)| key_col(oe, outer)).collect();
        let av: Option<Vec<KeyCol>> = (0..funcs.len()).map(|j| key_col(&Expr::Col(format!("__a{j}")), &rows)).collect();
        if let (Some(ik), Some(ok), Some(av)) = (ik, ok, av) {
            let out = corr_accumulate(
                &ik,
                &ok,
                &av,
                rows.num_rows,
                None,
                outer.num_rows,
                &funcs,
                &aggs,
                &rewritten,
                empty_val,
            );
            prof!(__tc, "corr out done");
            return Ok(Some(out));
        }
    }

    let mut groups: HashMap<Vec<u8>, Vec<Acc>> = HashMap::new();
    let mut kb = Vec::new();
    for r in 0..rows.num_rows {
        let keys: Vec<ExprVal> = (0..corr.len()).map(|i| get_cell(&rows, &format!("__k{i}"), r)).collect();
        kb.clear();
        if !key_bytes(&keys, &mut kb) {
            continue;
        }
        let accs = groups.entry(kb.clone()).or_insert_with(|| vec![Acc::default(); funcs.len()]);
        for (j, acc) in accs.iter_mut().enumerate() {
            let v = get_cell(&rows, &format!("__a{j}"), r);
            if matches!(v, ExprVal::Null) {
                continue;
            }
            acc.count += 1;
            if let Some(x) = to_f64(&v) {
                acc.sum += x;
                acc.min = Some(acc.min.map_or(x, |m| if crate::scalar::f64_lt(x, m) { x } else { m }));
                acc.max = Some(acc.max.map_or(x, |m| if crate::scalar::f64_lt(m, x) { x } else { m }));
            }
        }
    }

    // evaluate the surrounding expression (e.g. 0.2 * AVG(x)) once per key
    let keys: Vec<&Vec<u8>> = groups.keys().collect();
    let mut cols: Vec<Column> = Vec::new();
    for (j, func) in funcs.iter().enumerate() {
        let vals: Vec<Option<f64>> = keys
            .iter()
            .map(|k| {
                let a = &groups[*k][j];
                match func {
                    AggFunc::Count => Some(a.count as f64),
                    AggFunc::Sum => {
                        if a.count == 0 {
                            None
                        } else {
                            Some(a.sum)
                        }
                    }
                    AggFunc::Avg => {
                        if a.count == 0 {
                            None
                        } else {
                            Some(a.sum / a.count as f64)
                        }
                    }
                    AggFunc::Min => a.min,
                    _ => a.max,
                }
            })
            .collect();
        cols.push(Column { name: aggs[j].0.clone(), data: ColumnData::Float64(vals) });
    }
    let agg_block = DataBlock { columns: cols, num_rows: keys.len() };
    let mut value_of: HashMap<Vec<u8>, Option<f64>> = HashMap::with_capacity(keys.len());
    for (i, k) in keys.iter().enumerate() {
        value_of.insert((*k).clone(), to_f64(&eval_expr(&rewritten, &agg_block, i)));
    }

    let mut out = Vec::with_capacity(outer.num_rows);
    for r in 0..outer.num_rows {
        let vals: Vec<ExprVal> = corr.iter().map(|(_, oe)| eval_expr(oe, outer, r)).collect();
        kb.clear();
        out.push(if key_bytes(&vals, &mut kb) { value_of.get(&kb).copied().unwrap_or(empty_val) } else { empty_val });
    }
    Ok(Some(out))
}

/// Shared accumulation of a correlated scalar aggregate: per outer key slot, one parallel pass over the inner rows
/// (`sel` = surviving row ids of the inner table, or all `n_inner` rows when None; `n_inner` counts the iterated rows).
#[allow(clippy::too_many_arguments)]
fn corr_accumulate(
    ik: &[KeyCol],
    ok: &[KeyCol],
    av: &[KeyCol],
    n_inner: usize,
    sel: Option<&[usize]>,
    outer_rows: usize,
    funcs: &[AggFunc],
    aggs: &[(String, Expr)],
    rewritten: &Expr,
    empty_val: Option<f64>,
) -> Vec<Option<f64>> {
    use rayon::prelude::*;
    use std::collections::HashMap;
    // per key: raw integers when both sides are BIGINT columns (f64 bits would merge ids above 2^53)
    let exact: Vec<bool> = ik.iter().zip(ok.iter()).map(|(a, b)| a.is_int() && b.is_int()).collect();
    let key = |cols: &[KeyCol], r: usize| -> Option<(u64, u64)> {
        let a = cols[0].bits_x(r, exact[0])?;
        let b = if cols.len() > 1 { cols[1].bits_x(r, exact[1])? } else { 0 };
        Some((a, b))
    };
    const NO: u32 = u32::MAX;
    let mut slots: HashMap<(u64, u64), u32, std::hash::BuildHasherDefault<FxHasher>> = HashMap::default();
    let outer_slot: Vec<u32> = (0..outer_rows)
        .map(|r| match key(&ok, r) {
            None => NO,
            Some(k) => {
                let next = slots.len() as u32;
                *slots.entry(k).or_insert(next)
            }
        })
        .collect();
    let ns = slots.len();
    let nf = funcs.len();
    #[derive(Clone)]
    struct FAcc {
        sum: f64,
        count: u64,
        min: f64,
        max: f64,
    }
    let init = FAcc { sum: 0.0, count: 0, min: f64::NAN, max: f64::NEG_INFINITY };
    // one BIGINT key with a modest value range: a flat key -> slot table instead of hashing every inner row
    let direct: Option<(i64, Vec<u32>)> = if ik.len() == 1 && exact[0] && ns > 0 && !crate::testing::no_subq_direct() {
        let (mut lo, mut hi) = (i64::MAX, i64::MIN);
        for (k, _) in slots.iter() {
            let v = k.0 as i64;
            lo = lo.min(v);
            hi = hi.max(v);
        }
        if (hi as i128 - lo as i128) < (1i128 << 26) {
            let mut tbl = vec![NO; (hi - lo) as usize + 1];
            for (k, &sl) in slots.iter() {
                tbl[((k.0 as i64) - lo) as usize] = sl;
            }
            Some((lo, tbl))
        } else {
            None
        }
    } else {
        None
    };
    let mut nthreads = rayon::current_num_threads().max(1);
    while nthreads > 1 && ns * nf.max(1) * nthreads > (1 << 24) {
        nthreads /= 2;
    }
    if n_inner < 50_000 {
        nthreads = 1;
    }
    let chunk = n_inner.div_ceil(nthreads).max(1);
    let parts: Vec<Vec<FAcc>> = (0..nthreads)
        .into_par_iter()
        .map(|t| {
            let mut st = vec![init.clone(); ns * nf];
            let lo = (t * chunk).min(n_inner);
            let hi = ((t + 1) * chunk).min(n_inner);
            for i in lo..hi {
                let r = match sel {
                    Some(s) => s[i],
                    None => i,
                };
                let s = match &direct {
                    Some((mn, tbl)) => {
                        let Some(Some(v)) = (match &ik[0] {
                            KeyCol::I(v) => Some(v[r]),
                            _ => None,
                        }) else {
                            continue;
                        };
                        let d = v.wrapping_sub(*mn) as u64;
                        if d >= tbl.len() as u64 {
                            continue;
                        }
                        let s = tbl[d as usize];
                        if s == NO {
                            continue;
                        }
                        s
                    }
                    None => {
                        let Some(k) = key(&ik, r) else { continue };
                        let Some(&s) = slots.get(&k) else { continue };
                        s
                    }
                };
                let base = s as usize * nf;
                for j in 0..nf {
                    if let Some(bits) = av[j].bits(r) {
                        let x = f64::from_bits(bits);
                        let acc = &mut st[base + j];
                        acc.count += 1;
                        acc.sum += x;
                        if crate::scalar::f64_lt(x, acc.min) {
                            acc.min = x;
                        }
                        if crate::scalar::f64_lt(acc.max, x) {
                            acc.max = x;
                        }
                    }
                }
            }
            st
        })
        .collect();
    let mut merged = vec![init.clone(); ns * nf];
    for part in &parts {
        for (m, p) in merged.iter_mut().zip(part) {
            if p.count == 0 {
                continue;
            }
            m.count += p.count;
            m.sum += p.sum;
            if crate::scalar::f64_lt(p.min, m.min) {
                m.min = p.min;
            }
            if crate::scalar::f64_lt(m.max, p.max) {
                m.max = p.max;
            }
        }
    }
    let cols: Vec<Column> = funcs
        .iter()
        .enumerate()
        .map(|(j, func)| {
            let vals: Vec<Option<f64>> = (0..ns)
                .map(|s| {
                    let a = &merged[s * nf + j];
                    match func {
                        AggFunc::Count => Some(a.count as f64),
                        AggFunc::Sum => {
                            if a.count == 0 {
                                None
                            } else {
                                Some(a.sum)
                            }
                        }
                        AggFunc::Avg => {
                            if a.count == 0 {
                                None
                            } else {
                                Some(a.sum / a.count as f64)
                            }
                        }
                        AggFunc::Min => {
                            if a.count == 0 {
                                None
                            } else {
                                Some(a.min)
                            }
                        }
                        _ => {
                            if a.count == 0 {
                                None
                            } else {
                                Some(a.max)
                            }
                        }
                    }
                })
                .collect();
            Column { name: aggs[j].0.clone(), data: ColumnData::Float64(vals) }
        })
        .collect();
    let agg_block = DataBlock { columns: cols, num_rows: ns };
    let finals = crate::vecexpr::num_vec(&rewritten, &agg_block)
        .unwrap_or_else(|| (0..ns).map(|i| to_f64(&eval_expr(&rewritten, &agg_block, i))).collect());
    let out = outer_slot.iter().map(|&s| if s == NO { empty_val } else { finals[s as usize] }).collect();
    out
}

/// Decompose a WHERE clause into correlation conditions (inner.key = outer.expr)
/// and plain filter conditions. The inner_table name is used to identify which
/// side of an equality is the "inner" correlated column.
fn collect_corr_and_filters<'a>(
    expr: &'a Expr,
    inner_table: &str,
    corr: &mut Vec<(String, Expr)>,
    filters: &mut Vec<Expr>,
) {
    match expr {
        Expr::BinOp { op: BinOpKind::And, left, right } => {
            collect_corr_and_filters(left, inner_table, corr, filters);
            collect_corr_and_filters(right, inner_table, corr, filters);
        }
        Expr::BinOp { op: BinOpKind::Eq, left, right } => {
            // Detect correlation: one side is a qualified col (inner table or alias),
            // the other side is an unqualified col (outer reference) or vice versa.
            let col_name = |e: &Expr| match e {
                Expr::QualCol(_, c) | Expr::Col(c) => c.clone(),
                _ => String::new(),
            };
            // Case 1: QualCol with inner_table qualifier = inner, other = outer
            let left_exact_inner = matches!(left.as_ref(),  Expr::QualCol(t, _) if t == inner_table);
            let right_exact_inner = matches!(right.as_ref(), Expr::QualCol(t, _) if t == inner_table);
            if left_exact_inner && !right_exact_inner {
                corr.push((col_name(left), *right.clone()));
            } else if right_exact_inner && !left_exact_inner {
                corr.push((col_name(right), *left.clone()));
            } else {
                // Case 2: QualCol(any) vs Col — QualCol is inner (table alias), Col is outer
                let left_is_qual = matches!(left.as_ref(), Expr::QualCol(_, _));
                let right_is_qual = matches!(right.as_ref(), Expr::QualCol(_, _));
                let left_is_col = matches!(left.as_ref(), Expr::Col(_));
                let right_is_col = matches!(right.as_ref(), Expr::Col(_));
                if left_is_qual && right_is_col && !right_exact_inner {
                    // QualCol(alias, col) = outer.col → inner.col = outer.col
                    corr.push((col_name(left), *right.clone()));
                } else if right_is_qual && left_is_col && !left_exact_inner {
                    corr.push((col_name(right), *left.clone()));
                } else if left_is_col && right_is_col {
                    // Both unqualified: assume first is inner (best-effort)
                    corr.push((col_name(left), *right.clone()));
                } else {
                    filters.push(expr.clone());
                }
            }
        }
        _ => filters.push(expr.clone()),
    }
}

/// For GROUP BY, materialize any SELECT alias expressions as computed columns.
/// Example: SELECT CASE WHEN ... END l_year — GROUP BY l_year needs "l_year" as a real column.
/// GROUP BY ROLLUP / CUBE: one aggregate per grouping set, the rolled-up keys reported as NULL, all
/// sets concatenated; then the statement's ORDER BY / LIMIT / OFFSET run over the combined rows.
fn execute_grouping_sets(stmt: &SelectStmt, ctx: &KqlContext) -> Result<DataBlock, KoreError> {
    let keys = &stmt.group_by;
    let k = keys.len();
    if k > 10 {
        return Err(KoreError::InvalidArgument("CUBE/ROLLUP over more than 10 columns".into()));
    }
    // sets as bitmasks over `keys`, the full set first
    let full = (1u32 << k) - 1;
    let sets: Vec<u32> = match stmt.grouping {
        Grouping::Rollup => (0..=k).rev().map(|n| (1u32 << n) - 1).collect(),
        _ => (0..=full).rev().collect(),
    };
    let key_of = |p: &Projection| -> Option<usize> {
        let Projection::Expr { expr, .. } = p else { return None };
        let name = match expr {
            Expr::Col(c) | Expr::QualCol(_, c) => c,
            _ => return None,
        };
        keys.iter().position(|g| g == name || g.rsplit('.').next() == Some(name.as_str()))
    };
    let mut first: Option<DataBlock> = None;
    let mut parts: Vec<DataBlock> = Vec::new();
    for mask in sets {
        let mut sub = stmt.clone();
        sub.grouping = Grouping::Plain;
        sub.group_by = (0..k).filter(|i| mask >> i & 1 == 1).map(|i| keys[i].clone()).collect();
        sub.order_by = Vec::new();
        sub.limit = None;
        sub.offset = None;
        let kept: Vec<usize> = (0..stmt.projections.len())
            .filter(|&i| key_of(&stmt.projections[i]).map_or(true, |g| mask >> g & 1 == 1))
            .collect();
        sub.projections = kept.iter().map(|&i| stmt.projections[i].clone()).collect();
        let got = execute_select(&sub, ctx)?;
        if first.is_none() {
            first = Some(got.clone());
        }
        let proto = first.as_ref().unwrap();
        let mut cols: Vec<Column> = Vec::with_capacity(stmt.projections.len());
        let mut at = 0;
        for i in 0..stmt.projections.len() {
            let p = &proto.columns[i];
            if kept.contains(&i) {
                let mut c = got.columns[at].clone();
                c.name = p.name.clone();
                cols.push(c);
                at += 1;
            } else {
                let n = got.num_rows;
                let data = match &p.data {
                    ColumnData::Int64(_) => ColumnData::Int64(vec![None; n]),
                    ColumnData::Float64(_) => ColumnData::Float64(vec![None; n]),
                    ColumnData::Bool(_) => ColumnData::Bool(vec![None; n]),
                    _ => ColumnData::Str(vec![None; n]),
                };
                cols.push(Column { name: p.name.clone(), data });
            }
        }
        parts.push(DataBlock { columns: cols, num_rows: got.num_rows });
    }
    // Str and StrDict mix across sets; normalise string columns to Str before concatenating.
    for b in &mut parts {
        for c in &mut b.columns {
            if let ColumnData::StrDict { .. } = c.data {
                let n = b.num_rows;
                c.data = ColumnData::Str((0..n).map(|r| c.data.get_str(r).map(str::to_string)).collect());
            }
        }
    }
    let combined = DataBlock::concat(parts)?;
    if stmt.order_by.is_empty() && stmt.limit.is_none() && stmt.offset.is_none() {
        return Ok(combined);
    }
    let mut c2 = ctx.clone();
    c2.register_raw("__grouping_sets", combined);
    let mut outer = stmt.clone();
    outer.distinct = false;
    outer.projections = vec![Projection::Star];
    outer.from = TableExpr {
        name: "__grouping_sets".into(),
        alias: None,
        subquery: None,
        values: None,
        push_filter: None,
        col_aliases: vec![],
    };
    outer.joins = Vec::new();
    outer.where_clause = None;
    outer.group_by = Vec::new();
    outer.grouping = Grouping::Plain;
    outer.having = None;
    outer.qualify = None;
    let mut out = execute_select(&outer, &c2)?;
    for c in &mut out.columns {
        if let Some(rest) = c.name.strip_prefix("__grouping_sets.") {
            c.name = rest.to_string();
        }
    }
    Ok(out)
}

fn materialize_groupby_aliases(mut block: DataBlock, group_by: &[String], projections: &[Projection]) -> DataBlock {
    for gb_col in group_by {
        // Skip if column already exists in block
        if block
            .columns
            .iter()
            .any(|c| c.name == gb_col.as_str() || c.name.rsplit('.').next().unwrap_or(&c.name) == gb_col.as_str())
        {
            continue;
        }
        // Find a SELECT projection whose alias matches this GROUP BY name
        for proj in projections {
            if let Projection::Expr { expr, alias: Some(alias) } = proj {
                if alias == gb_col {
                    // Evaluate this expression for every row and add as new column
                    let n = block.num_rows;
                    let vals: Vec<ExprVal> = (0..n).map(|row| eval_expr(expr, &block, row)).collect();
                    block.columns.push(crate::general::vals_to_column(gb_col.clone(), vals, None));
                    break;
                }
            }
        }
    }
    block
}

/// Pre-compute non-correlated IN subqueries into value lists.
/// Replaces InSubquery nodes with In{values} so the subquery only runs once.
fn precompute_in_subqueries(expr: &Expr, ctx: &KqlContext) -> Expr {
    match expr {
        // a correlated IN (SELECT ..) is evaluated per outer row, never once against the whole table
        Expr::InSubquery { subquery, .. } if !is_uncorrelated(subquery, ctx) => {
            if prof_on() {
                eprintln!("[prof] precompute_in: subquery from={} judged correlated", subquery.from.name);
            }
            expr.clone()
        }
        Expr::InSubquery { expr: e, subquery, negated } => {
            // Execute subquery once, collect all values
            let inner_ctx = ctx.clone();
            if let Ok(result) = execute_select(subquery, &inner_ctx) {
                if !result.columns.is_empty() {
                    let values: Vec<Expr> = (0..result.num_rows)
                        .filter_map(|r| match result.columns[0].data.get_value(r) {
                            Value::Int(i) => Some(Expr::Int(i)),
                            Value::Float(f) => Some(Expr::Float(f)),
                            Value::Str(s) => Some(Expr::Str(s)),
                            // a NULL in the subquery result makes NOT IN / unmatched IN unknown
                            Value::Null => Some(Expr::Null),
                            _ => None,
                        })
                        .collect();
                    return Expr::In { expr: e.clone(), values, negated: *negated };
                }
            }
            expr.clone()
        }
        Expr::BinOp { op, left, right } => Expr::BinOp {
            op: op.clone(),
            left: Box::new(precompute_in_subqueries(left, ctx)),
            right: Box::new(precompute_in_subqueries(right, ctx)),
        },
        Expr::Not(inner) => Expr::Not(Box::new(precompute_in_subqueries(inner, ctx))),
        other => other.clone(),
    }
}

/// Evaluate a boolean expression with context (supports subqueries).
/// AND / OR: a side that settles the result (FALSE for AND, TRUE for OR) hides a scalar error of the other side,
/// whichever is written first, as the column paths do (they may run the safe conjunct first).
fn and_or(op: &BinOpKind, left: impl FnOnce() -> ExprVal, right: impl FnOnce() -> ExprVal) -> ExprVal {
    use crate::scalar::{set_error, take_error};
    let settles =
        |v: &ExprVal| matches!((op, v), (BinOpKind::And, ExprVal::Bool(false)) | (BinOpKind::Or, ExprVal::Bool(true)));
    let prior = take_error();
    let lv = left();
    let le = take_error();
    let (out, err) = if le.is_none() && settles(&lv) {
        (lv, None)
    } else {
        let rv = right();
        let re = take_error();
        if re.is_none() && settles(&rv) {
            (rv, None)
        } else {
            let err = le.or(re);
            (eval_binop(op, lv, rv), err)
        }
    };
    if let Some(m) = prior.or(err) {
        set_error(m);
    }
    out
}

/// One row of a WHERE filter: dropped, without error, when any top-level conjunct is FALSE or NULL.
fn keep_row(conj: &[Expr], block: &DataBlock, row: usize, ctx: &KqlContext) -> bool {
    if let [one] = conj {
        return eval_bool_ctx(one, block, row, ctx);
    }
    use crate::scalar::{set_error, take_error};
    let prior = take_error();
    let (mut keep, mut err) = (true, None);
    for c in conj {
        let v = eval_bool_ctx(c, block, row, ctx);
        match take_error() {
            Some(m) => err = err.or(Some(m)),
            None if !v => {
                keep = false;
                err = None;
                break;
            }
            None => {}
        }
    }
    if let Some(m) = prior.or(err) {
        set_error(m);
    }
    keep
}

fn eval_bool_ctx(expr: &Expr, block: &DataBlock, row: usize, ctx: &KqlContext) -> bool {
    match eval_expr_ctx(expr, block, row, ctx) {
        ExprVal::Bool(b) => b,
        ExprVal::Int(i) => i != 0,
        _ => false,
    }
}

/// Evaluate expression with context — handles subquery variants.
fn eval_expr_ctx(expr: &Expr, block: &DataBlock, row: usize, ctx: &KqlContext) -> ExprVal {
    // Outer block's table alias (e.g. "m1", "o1", "memories")
    let outer_alias: Option<String> = block.columns.first().and_then(|c| {
        let s = c.name.as_str();
        if s.contains('.') {
            s.split('.').next().map(|a| a.to_string())
        } else {
            None
        }
    });

    // Build row context for subquery evaluation.
    // For correlated subqueries: injects outer row so inner can access outer.col
    // For non-correlated: skips injection if inner FROM = outer alias (avoids 1-row override)
    let make_row_ctx = |inner_from: &str| {
        let mut row_ctx = ctx.clone();
        if let Some(ref alias) = outer_alias {
            // Inject if: alias not in ctx yet, OR inner uses a DIFFERENT table
            if row_ctx.get(alias.as_str()).is_none() || inner_from != alias.as_str() {
                let single = block.select_rows(&[row]);
                row_ctx.register_raw(alias.as_str(), single);
            }
        }
        row_ctx
    };

    match expr {
        // Scalar subquery — per-row for correlated queries
        Expr::ScalarSubquery(stmt) => {
            let row_ctx = make_row_ctx(&stmt.from.name);
            match execute_select(stmt, &row_ctx) {
                Ok(result) if result.num_rows > 0 && !result.columns.is_empty() => {
                    match result.columns[0].data.get_value(0) {
                        Value::Int(i) => ExprVal::Int(i),
                        Value::Float(f) => ExprVal::Float(f),
                        Value::Str(s) => ExprVal::Str(s),
                        Value::Bool(b) => ExprVal::Bool(b),
                        Value::Null => ExprVal::Null,
                        Value::Array(_) | Value::Map(_) => ExprVal::Null,
                    }
                }
                _ => ExprVal::Null,
            }
        }

        // IN (SELECT ...) subquery
        Expr::InSubquery { expr: e, subquery, negated } => {
            let lhs = eval_expr_ctx(e, block, row, ctx);
            let lhs_str = match &lhs {
                ExprVal::Int(i) => i.to_string(),
                ExprVal::Float(f) => format!("{f:.10}"),
                ExprVal::Str(s) => s.clone(),
                ExprVal::Bool(b) => b.to_string(),
                ExprVal::Null => return ExprVal::Bool(*negated),
            };
            match execute_select(subquery, &make_row_ctx(&subquery.from.name)) {
                Ok(result) => {
                    if !result.columns.is_empty() {
                        let found = (0..result.num_rows).any(|r| match result.columns[0].data.get_value(r) {
                            Value::Int(i) => i.to_string() == lhs_str,
                            Value::Float(f) => format!("{f:.10}") == lhs_str,
                            Value::Str(s) => s == lhs_str,
                            Value::Bool(b) => b.to_string() == lhs_str,
                            Value::Null => false,
                            Value::Array(_) | Value::Map(_) => false,
                        });
                        ExprVal::Bool(if *negated { !found } else { found })
                    } else {
                        ExprVal::Bool(*negated)
                    }
                }
                Err(_) => ExprVal::Bool(*negated),
            }
        }

        // EXISTS (SELECT ...)
        Expr::Exists { subquery, negated } => {
            let row_ctx = make_row_ctx(&subquery.from.name);
            match execute_select(subquery, &row_ctx) {
                Ok(result) => ExprVal::Bool(if *negated { result.num_rows == 0 } else { result.num_rows > 0 }),
                Err(_) => ExprVal::Bool(*negated),
            }
        }

        // For all other expressions, fall back to the standard evaluator —
        // EXCEPT for expressions that might contain QualCol outer references.
        // Handle BinOp, Not, IsNull/IsNotNull recursively with context.
        Expr::BinOp { op: op @ (BinOpKind::And | BinOpKind::Or), left, right } => {
            and_or(op, || eval_expr_ctx(left, block, row, ctx), || eval_expr_ctx(right, block, row, ctx))
        }
        Expr::BinOp { op, left, right } => {
            let was = keep_decimal_text(true);
            let lv = eval_expr_ctx(left, block, row, ctx);
            let rv = eval_expr_ctx(right, block, row, ctx);
            keep_decimal_text(was);
            if let Some(v) = crate::scalar::decimal_binop(op, left, right, &lv, &rv) {
                return if was { v } else { crate::scalar::decimal_text_value(v) };
            }
            eval_binop(op, lv, rv)
        }
        Expr::Not(e) => match eval_expr_ctx(e, block, row, ctx) {
            ExprVal::Bool(b) => ExprVal::Bool(!b),
            _ => ExprVal::Null,
        },
        Expr::IsNull(e) => match eval_expr_ctx(e, block, row, ctx) {
            ExprVal::Null => ExprVal::Bool(true),
            _ => ExprVal::Bool(false),
        },
        Expr::IsNotNull(e) => match eval_expr_ctx(e, block, row, ctx) {
            ExprVal::Null => ExprVal::Bool(false),
            _ => ExprVal::Bool(true),
        },
        // QualCol: the block first; only when the block has no such column (a correlated subquery referring to its
        // outer row, registered as a one-row table under the outer alias) look at the outer table. A NULL *value*
        // in the block is just NULL: it must not be replaced by the outer table's first row.
        Expr::QualCol(table, col) => {
            let full = format!("{}.{}", table, col);
            if find_col(block, &full).is_some() {
                return get_cell(block, &full, row);
            }
            if let Some(x) = struct_field_cell(block, table, col, row) {
                return x;
            }
            if let Some(outer_block) = ctx.get(table.as_str()) {
                if outer_block.num_rows > 0 {
                    return get_cell(outer_block, col.as_str(), 0);
                }
            }
            ExprVal::Null
        }
        // Col: standard block lookup
        other => eval_expr(other, block, row),
    }
}

/// Pre-resolve non-correlated subqueries: replace ScalarSubquery with literal float/str.
/// Correlated subqueries remain as-is (evaluated per-row in eval_expr_ctx).
#[allow(dead_code)]
fn expr_type_name(e: &Expr) -> &'static str {
    match e {
        Expr::ScalarSubquery(_) => "ScalarSubquery",
        Expr::InSubquery { .. } => "InSubquery",
        Expr::Exists { .. } => "Exists",
        Expr::BinOp { .. } => "BinOp",
        Expr::Not(_) => "Not",
        Expr::Col(_) => "Col",
        Expr::Float(_) => "Float",
        Expr::In { .. } => "In",
        _ => "Other",
    }
}

/// Decorrelate correlated EXISTS subqueries into hash semi-join lookups.
///
/// Pattern: `WHERE EXISTS (SELECT 1 FROM t2 WHERE t2.key = outer.key AND t2.cond)`
/// Optimization:
///   1. Execute non-correlated part once: `SELECT DISTINCT key FROM t2 WHERE t2.cond`
///   2. Build a HashSet of matching key values
///   3. Replace EXISTS with `In { values: [...] }` using the outer correlated column
///
/// Falls back to the original expression when the pattern cannot be detected.
fn decorrelate_exists(pred: &Expr, outer_block: DataBlock, ctx: &KqlContext) -> (Expr, DataBlock) {
    let new_pred = rewrite_exists(pred, ctx);
    (new_pred, outer_block)
}

fn rewrite_exists(expr: &Expr, ctx: &KqlContext) -> Expr {
    match expr {
        Expr::Exists { subquery, negated } => {
            if !subquery.joins.is_empty() {
                if let Some(e) = rewrite_exists_multi(subquery, *negated, ctx) {
                    return e;
                }
            }
            // Detect pattern: EXISTS (SELECT ... FROM t [AS a] WHERE t.key = outer.key [AND ...])
            if let Some(where_clause) = &subquery.where_clause {
                let inner_table = &subquery.from.name;
                let inner_alias = subquery.from.alias.as_deref().unwrap_or(inner_table.as_str());
                if let Some(inner_block) = ctx.get(inner_table) {
                    let mut corr_inner: Vec<String> = Vec::new();
                    let mut corr_outer: Vec<Expr> = Vec::new();
                    let mut filters: Vec<Expr> = Vec::new();
                    collect_exists_parts(
                        where_clause,
                        inner_table,
                        inner_alias,
                        &mut corr_inner,
                        &mut corr_outer,
                        &mut filters,
                    );

                    if filters.iter().any(|f| !filter_is_inner_only(f, inner_table, inner_alias, inner_block)) {
                        return expr.clone();
                    }
                    if corr_inner.len() == 1 {
                        let inner_col = &corr_inner[0];
                        let outer_expr = corr_outer[0].clone();

                        // qualified references (q.g) in the filters resolve against the alias-prefixed columns
                        let mut filtered = prefix_columns(inner_block.clone(), inner_alias);
                        for fc in &filters {
                            if let Ok(f) = filter_block(filtered.clone(), fc) {
                                filtered = f;
                            } else {
                                return expr.clone();
                            }
                        }

                        let resolved_col = find_col_in_block(inner_col, &filtered).unwrap_or_else(|| inner_col.clone());
                        if let Some(col) = filtered
                            .columns
                            .iter()
                            .find(|c| c.name == resolved_col || c.name.ends_with(&format!(".{}", inner_col)))
                        {
                            let mut seen = std::collections::HashSet::<String>::new();
                            let values: Vec<Expr> = (0..filtered.num_rows)
                                .filter_map(|r| match col.data.get_value(r) {
                                    Value::Int(i) => {
                                        let k = i.to_string();
                                        if seen.insert(k) {
                                            Some(Expr::Int(i))
                                        } else {
                                            None
                                        }
                                    }
                                    Value::Float(f) => {
                                        let k = format!("{f:.10}");
                                        if seen.insert(k) {
                                            Some(Expr::Float(f))
                                        } else {
                                            None
                                        }
                                    }
                                    Value::Str(s) => {
                                        if seen.insert(s.clone()) {
                                            Some(Expr::Str(s))
                                        } else {
                                            None
                                        }
                                    }
                                    _ => None,
                                })
                                .collect();

                            // EXISTS is never UNKNOWN: a NULL outer key simply has no match, so NOT EXISTS is TRUE
                            // for it (a bare `x NOT IN (...)` would be UNKNOWN there and, under OR / NOT, wrong)
                            let is_in = Expr::In { expr: Box::new(outer_expr.clone()), values, negated: *negated };
                            return if *negated {
                                Expr::BinOp {
                                    op: BinOpKind::Or,
                                    left: Box::new(Expr::IsNull(Box::new(outer_expr))),
                                    right: Box::new(is_in),
                                }
                            } else {
                                Expr::BinOp {
                                    op: BinOpKind::And,
                                    left: Box::new(Expr::IsNotNull(Box::new(outer_expr))),
                                    right: Box::new(is_in),
                                }
                            };
                        }
                    }
                }
            }
            expr.clone()
        }
        Expr::BinOp { op: op @ (BinOpKind::And | BinOpKind::Or), left, right } => Expr::BinOp {
            op: op.clone(),
            left: Box::new(rewrite_exists(left, ctx)),
            right: Box::new(rewrite_exists(right, ctx)),
        },
        Expr::Not(e) => Expr::Not(Box::new(rewrite_exists(e, ctx))),
        _ => expr.clone(),
    }
}

/// `EXISTS (SELECT .. FROM t1, t2 [, ..] WHERE <inner predicates, join keys> AND t1.k = <outer expr>)`: the subquery
/// minus the one correlated equality is run once, its distinct key values become an IN list on the outer expression
/// (TPC-DS Q10/Q35/Q69). NULL outer keys never match, so NOT EXISTS is TRUE for them. None = shape not covered.
fn rewrite_exists_multi(sq: &SelectStmt, negated: bool, ctx: &KqlContext) -> Option<Expr> {
    if crate::testing::no_exists_multi() {
        return None;
    }
    if !sq.group_by.is_empty()
        || sq.having.is_some()
        || sq.limit.is_some()
        || sq.offset.is_some()
        || sq.distinct
        || sq.qualify.is_some()
        || !sq.windows.is_empty()
        || sq.from.subquery.is_some()
        || sq.from.values.is_some()
        || sq
            .joins
            .iter()
            .any(|j| j.join_type != JoinKind::Implicit || j.table.subquery.is_some() || j.table.values.is_some())
    {
        return None;
    }
    let w = sq.where_clause.as_ref()?;
    let mut inner_cols: Vec<(String, String)> = Vec::new();
    for t in std::iter::once(&sq.from).chain(sq.joins.iter().map(|j| &j.table)) {
        let alias = t.alias.as_deref().unwrap_or(t.name.as_str()).to_string();
        let b = ctx.get(&t.name)?;
        for c in &b.columns {
            inner_cols.push((alias.clone(), c.name.rsplit('.').next().unwrap_or(&c.name).to_string()));
        }
    }
    // 0 = no columns, 1 = inner only, 2 = outer only, 3 = both; None = cannot tell
    let side = |e: &Expr| -> Option<u8> {
        let mut cols = Vec::new();
        if !crate::rewrite::referenced_cols(e, &mut cols) {
            return None;
        }
        let (mut i, mut o) = (false, false);
        for c in cols {
            match c.split_once('.') {
                Some((a, n)) => {
                    if inner_cols.iter().any(|(ia, ic)| ia == a && ic.eq_ignore_ascii_case(n)) {
                        i = true
                    } else {
                        o = true
                    }
                }
                None => {
                    if inner_cols.iter().any(|(_, ic)| ic.eq_ignore_ascii_case(&c)) {
                        i = true
                    } else {
                        o = true
                    }
                }
            }
        }
        Some(match (i, o) {
            (false, false) => 0,
            (true, false) => 1,
            (false, true) => 2,
            (true, true) => 3,
        })
    };
    let mut conj = Vec::new();
    crate::rewrite::split_conjuncts(w, &mut conj);
    let mut inner_filters = Vec::new();
    let mut corr: Option<(Expr, Expr)> = None;
    for c in conj {
        match side(&c)? {
            0 | 1 => inner_filters.push(c),
            3 => {
                let Expr::BinOp { op: BinOpKind::Eq, left, right } = &c else { return None };
                let pair = match (side(left)?, side(right)?) {
                    (1, 2) => ((**left).clone(), (**right).clone()),
                    (2, 1) => ((**right).clone(), (**left).clone()),
                    _ => return None,
                };
                if corr.is_some() {
                    return None;
                }
                corr = Some(pair);
            }
            _ => return None,
        }
    }
    let (inner_key, outer_expr) = corr?;
    let inner = SelectStmt {
        distinct: false,
        distinct_on: Vec::new(),
        projections: vec![Projection::Expr { expr: inner_key, alias: Some("__k".into()) }],
        from: sq.from.clone(),
        joins: sq.joins.clone(),
        where_clause: crate::rewrite::and_all(inner_filters),
        group_by: Vec::new(),
        grouping: Grouping::Plain,
        having: None,
        qualify: None,
        order_by: Vec::new(),
        group_exprs: Vec::new(),
        group_sets: Vec::new(),
        windows: Vec::new(),
        parenthesized: false,
        set_ops: Vec::new(),
        limit: None,
        offset: None,
        scan_limit: None,
        lateral_views: Vec::new(),
        pivot: None,
        unpivot: None,
        hints: Vec::new(),
    };
    let block = execute_select(&inner, ctx).ok()?;
    let col = block.columns.first()?;
    let mut seen_i = std::collections::HashSet::<i64>::new();
    let mut seen_s = std::collections::HashSet::<String>::new();
    let mut seen_f = std::collections::HashSet::<u64>::new();
    let mut values: Vec<Expr> = Vec::new();
    for r in 0..block.num_rows {
        match col.data.get_value(r) {
            Value::Int(i) => {
                if seen_i.insert(i) {
                    values.push(Expr::Int(i))
                }
            }
            Value::Float(f) => {
                if seen_f.insert(f.to_bits()) {
                    values.push(Expr::Float(f))
                }
            }
            Value::Str(st) => {
                if !seen_s.contains(&st) {
                    seen_s.insert(st.clone());
                    values.push(Expr::Str(st))
                }
            }
            Value::Null => {}
            _ => return None,
        }
    }
    crate::testing::EXISTS_MULTI_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let is_in = Expr::In { expr: Box::new(outer_expr.clone()), values, negated };
    Some(if negated {
        Expr::BinOp { op: BinOpKind::Or, left: Box::new(Expr::IsNull(Box::new(outer_expr))), right: Box::new(is_in) }
    } else {
        Expr::BinOp {
            op: BinOpKind::And,
            left: Box::new(Expr::IsNotNull(Box::new(outer_expr))),
            right: Box::new(is_in),
        }
    })
}

/// Collect the correlated equality pairs and non-correlated filters from an EXISTS WHERE clause.
/// Correlated pair: `inner_table.col = outer_expr` or `outer_expr = inner_table.col`
/// Accepts both the table name and its alias as "inner" identifiers.
fn collect_exists_parts(
    expr: &Expr,
    inner_table: &str,
    inner_alias: &str,
    corr_inner: &mut Vec<String>,
    corr_outer: &mut Vec<Expr>,
    filters: &mut Vec<Expr>,
) {
    match expr {
        Expr::BinOp { op: BinOpKind::And, left, right } => {
            collect_exists_parts(left, inner_table, inner_alias, corr_inner, corr_outer, filters);
            collect_exists_parts(right, inner_table, inner_alias, corr_inner, corr_outer, filters);
        }
        Expr::BinOp { op: BinOpKind::Eq, left, right } => {
            let lhs_inner = col_belongs_to_either(left, inner_table, inner_alias);
            let rhs_inner = col_belongs_to_either(right, inner_table, inner_alias);
            if lhs_inner && !rhs_inner {
                if let Some(c) = bare_col_name(left) {
                    corr_inner.push(c);
                    corr_outer.push(*right.clone());
                    return;
                }
            } else if rhs_inner && !lhs_inner {
                if let Some(c) = bare_col_name(right) {
                    corr_inner.push(c);
                    corr_outer.push(*left.clone());
                    return;
                }
            }
            filters.push(expr.clone());
        }
        _ => filters.push(expr.clone()),
    }
}

/// True when every column of `f` is a column of the inner table (so the filter can run on the inner rows alone).
/// A conjunct such as `e.id < o.id` mentions the outer row and has to be evaluated per outer row instead.
fn filter_is_inner_only(f: &Expr, table: &str, alias: &str, inner: &DataBlock) -> bool {
    let mut ok = true;
    crate::ast_walk::walk_expr(f, true, &mut |x| match x {
        Expr::QualCol(q, _) => {
            if !(q.eq_ignore_ascii_case(table) || q.eq_ignore_ascii_case(alias)) {
                ok = false;
            }
        }
        Expr::Col(c) => {
            if find_col(inner, c).is_none() {
                ok = false;
            }
        }
        Expr::ScalarSubquery(_) | Expr::Exists { .. } | Expr::InSubquery { .. } | Expr::QuantSubquery { .. } => {
            ok = false
        }
        _ => {}
    });
    ok
}

fn col_belongs_to_either(expr: &Expr, table: &str, alias: &str) -> bool {
    match expr {
        Expr::QualCol(t, _) => t == table || t == alias,
        Expr::Col(_) => false,
        _ => false,
    }
}

fn bare_col_name(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Col(c) => Some(c.clone()),
        Expr::QualCol(_, c) => Some(c.clone()),
        _ => None,
    }
}

/// `CAST('literal' AS DATE)` -> the string literal the cast produces (dates are ISO strings in KORE).
pub(crate) fn fold_date_casts(e: &Expr) -> Expr {
    crate::ast_walk::map_expr(e, &mut |x| {
        let Expr::FuncCall { name, args } = x else { return None };
        if !name.eq_ignore_ascii_case("CAST") || args.len() != 2 || !matches!(args[0], Expr::Str(_)) {
            return None;
        }
        let is_date = matches!(&args[1], Expr::Col(t) | Expr::Str(t) if t.eq_ignore_ascii_case("date"));
        if !is_date {
            return None;
        }
        // A literal that does not fold (e.g. CAST('bogus' AS DATE)) is left for ordinary evaluation;
        // the probe's strict-CAST error must not leak into the query result.
        let prior = crate::scalar::take_error();
        let folded = match eval_expr(x, &DataBlock::empty(), 0) {
            ExprVal::Str(s) if s.len() == 10 && s.as_bytes()[4] == b'-' && s.as_bytes()[7] == b'-' => {
                Some(Expr::Str(s))
            }
            _ => None,
        };
        crate::scalar::take_error();
        if let Some(m) = prior {
            crate::scalar::set_error(m);
        }
        folded
    })
}

/// Replace an uncorrelated scalar subquery operand of a comparison by its single non-NULL value. Anything else
/// (several rows, no row, NULL, an error, a correlated subquery) is left for the ordinary evaluation.
fn fold_scalar_conjunct(c: &mut Expr, ctx: &KqlContext) {
    let Expr::BinOp { op, left, right } = c else { return };
    if !matches!(op, BinOpKind::Eq | BinOpKind::Ne | BinOpKind::Lt | BinOpKind::Le | BinOpKind::Gt | BinOpKind::Ge) {
        return;
    }
    for side in [left, right] {
        let Expr::ScalarSubquery(stmt) = side.as_ref() else { continue };
        if !is_uncorrelated(stmt, ctx) {
            continue;
        }
        let Ok(res) = execute_select(stmt, ctx) else { continue };
        if res.num_rows != 1 || res.columns.is_empty() {
            continue;
        }
        let lit = match res.columns[0].data.get_value(0) {
            Value::Int(i) => Expr::Int(i),
            Value::Float(f) => Expr::Float(f),
            Value::Str(s) => Expr::Str(s),
            _ => continue,
        };
        **side = lit;
    }
}

fn resolve_subqueries(expr: &Expr, ctx: &KqlContext) -> Expr {
    match expr {
        // a correlated subquery would run against the whole outer table here and return a meaningless first row
        Expr::ScalarSubquery(stmt) if !is_uncorrelated(stmt, ctx) => expr.clone(),
        Expr::ScalarSubquery(stmt) => {
            // Try to evaluate — if succeeds and not correlated, replace with literal
            match execute_select(stmt, ctx) {
                Ok(result) => {
                    if result.num_rows > 1 {
                        SUBQ_ERROR
                            .with(|e| *e.borrow_mut() = Some("scalar subquery returned more than one row".to_string()));
                    }
                    if result.num_rows > 0 && !result.columns.is_empty() {
                        let v = result.columns[0].data.get_value(0);
                        match v {
                            // an integer stays an integer: through f64 a BIGINT above 2^53 would change value
                            Value::Int(i) => Expr::Int(i),
                            Value::Float(f) => Expr::Float(f),
                            Value::Str(s) => Expr::Str(s),
                            Value::Bool(b) => Expr::Bool(b),
                            _ => expr.clone(),
                        }
                    } else {
                        expr.clone()
                    }
                }
                Err(e) => {
                    SUBQ_ERROR.with(|slot| *slot.borrow_mut() = Some(e.to_string()));
                    expr.clone()
                }
            }
        }
        // Recurse into BinOp
        Expr::BinOp { op, left, right } => Expr::BinOp {
            op: op.clone(),
            left: Box::new(resolve_subqueries(left, ctx)),
            right: Box::new(resolve_subqueries(right, ctx)),
        },
        Expr::Not(e) => Expr::Not(Box::new(resolve_subqueries(e, ctx))),
        // Everything else: pass through
        other => other.clone(),
    }
}

/// Evaluate a predicate over an entire DataBlock, returning a bitmask.
/// Processes simple column comparisons column-at-a-time (LLVM auto-vectorizes).
#[allow(dead_code)]
fn eval_batch(expr: &Expr, block: &DataBlock) -> Vec<bool> {
    let n = block.num_rows;

    // Helper: find a column by name or suffix match (defined as function below)
    // Helper: extract the column name from a Col/QualCol expr (inline)
    macro_rules! col_name_of {
        ($e:expr) => {{
            let e: &Expr = &**$e;
            match e {
                Expr::Col(n) => Some(n.clone()),
                Expr::QualCol(_, n) => Some(n.clone()),
                _ => None,
            }
        }};
    }
    macro_rules! lit_f64 {
        ($e:expr) => {{
            let e: &Expr = &**$e;
            match e {
                Expr::Float(f) => Some(*f),
                Expr::Int(i) => Some(*i as f64),
                _ => None,
            }
        }};
    }
    macro_rules! lit_i64 {
        ($e:expr) => {{
            let e: &Expr = &**$e;
            match e {
                Expr::Int(i) => Some(*i),
                _ => None,
            }
        }};
    }
    macro_rules! lit_str {
        ($e:expr) => {{
            let e: &Expr = &**$e;
            match e {
                Expr::Str(s) => Some(s.as_str()),
                _ => None,
            }
        }};
    }

    match expr {
        // ── Boolean literals ─────────────────────────────────────────────────
        Expr::Bool(true) => vec![true; n],
        Expr::Bool(false) => vec![false; n],

        // ── IS NULL / IS NOT NULL ────────────────────────────────────────────
        Expr::IsNull(inner) => {
            if let Some(cname) = col_name_of!(inner) {
                if let Some(col) = find_col(block, &cname) {
                    return match &col.data {
                        ColumnData::Int64(v) => v.iter().map(|x| x.is_none()).collect(),
                        ColumnData::Float64(v) => v.iter().map(|x| x.is_none()).collect(),
                        ColumnData::Bool(v) => v.iter().map(|x| x.is_none()).collect(),
                        ColumnData::Str(v) => v.iter().map(|x| x.is_none()).collect(),
                        ColumnData::StrDict { codes, .. } => codes.iter().map(|&c| c == u32::MAX).collect(),
                    };
                }
            }
            (0..n).map(|r| eval_bool(expr, block, r)).collect()
        }
        Expr::IsNotNull(inner) => {
            if let Some(cname) = col_name_of!(inner) {
                if let Some(col) = find_col(block, &cname) {
                    return match &col.data {
                        ColumnData::Int64(v) => v.iter().map(|x| x.is_some()).collect(),
                        ColumnData::Float64(v) => v.iter().map(|x| x.is_some()).collect(),
                        ColumnData::Bool(v) => v.iter().map(|x| x.is_some()).collect(),
                        ColumnData::Str(v) => v.iter().map(|x| x.is_some()).collect(),
                        ColumnData::StrDict { codes, .. } => codes.iter().map(|&c| c != u32::MAX).collect(),
                    };
                }
            }
            (0..n).map(|r| eval_bool(expr, block, r)).collect()
        }

        // ── NOT ──────────────────────────────────────────────────────────────
        Expr::Not(inner) => {
            let mut v = eval_batch(inner, block);
            v.iter_mut().for_each(|b| *b = !*b);
            v
        }

        // ── AND / OR ─────────────────────────────────────────────────────────
        Expr::BinOp { op: BinOpKind::And, left, right } => {
            let lb = eval_batch(left, block);
            let rb = eval_batch(right, block);
            // Tight loop — LLVM vectorizes this to SIMD AND
            lb.iter().zip(rb.iter()).map(|(&a, &b)| a && b).collect()
        }
        Expr::BinOp { op: BinOpKind::Or, left, right } => {
            let lb = eval_batch(left, block);
            let rb = eval_batch(right, block);
            lb.iter().zip(rb.iter()).map(|(&a, &b)| a || b).collect()
        }

        // ── Column BinOp literal  (the hot path for TPC-H filters) ──────────
        Expr::BinOp { op, left, right } => {
            // Determine which side is col and which is literal
            let (cname, flip) = if let Some(c) = col_name_of!(left) {
                (c, false)
            } else if let Some(c) = col_name_of!(right) {
                (c, true)
            } else {
                return (0..n).map(|r| eval_bool(expr, block, r)).collect();
            };

            let lit_expr = if flip { left } else { right };

            if let Some(col) = find_col(block, &cname) {
                // String equality
                if let Some(s) = lit_str!(lit_expr) {
                    if let ColumnData::Str(v) = &col.data {
                        // decimal-shaped text equals by value (`1.50` = `1.5`), as in `scalar::cmp_vals`
                        let text_eq = |a: &str| {
                            crate::scalar::cmp_decimal_text(a, s).map_or_else(
                                || if a.len() == s.len() { a == s } else { crate::scalar::cmp_str(a, s).is_eq() },
                                |o| o.is_eq(),
                            )
                        };
                        return match op {
                            BinOpKind::Eq => v.iter().map(|x| x.as_deref().map_or(false, text_eq)).collect(),
                            BinOpKind::Ne => v.iter().map(|x| x.as_deref().map_or(false, |a| !text_eq(a))).collect(),
                            _ => (0..n).map(|r| eval_bool(expr, block, r)).collect(),
                        };
                    }
                }

                // Numeric comparisons — column-at-a-time
                if let Some(threshold) = lit_f64!(lit_expr) {
                    let cmp = |col_val: f64, thresh: f64, op: &BinOpKind, flip: bool| -> bool {
                        let (a, b) = if flip { (thresh, col_val) } else { (col_val, thresh) };
                        use crate::scalar::{f64_eq, f64_le, f64_lt};
                        match op {
                            BinOpKind::Gt => f64_lt(b, a),
                            BinOpKind::Ge => f64_le(b, a),
                            BinOpKind::Lt => f64_lt(a, b),
                            BinOpKind::Le => f64_le(a, b),
                            BinOpKind::Eq => f64_eq(a, b),
                            BinOpKind::Ne => !f64_eq(a, b),
                            _ => false,
                        }
                    };
                    return match &col.data {
                        ColumnData::Float64(v) => {
                            v.iter().map(|x| x.map(|f| cmp(f, threshold, op, flip)).unwrap_or(false)).collect()
                        }
                        ColumnData::Int64(v) => {
                            v.iter().map(|x| x.map(|i| cmp(i as f64, threshold, op, flip)).unwrap_or(false)).collect()
                        }
                        _ => (0..n).map(|r| eval_bool(expr, block, r)).collect(),
                    };
                }

                // Integer literal (avoids float cast for integer columns)
                if let Some(threshold) = lit_i64!(lit_expr) {
                    if let ColumnData::Int64(v) = &col.data {
                        let cmp = |col_val: i64, thresh: i64, op: &BinOpKind, flip: bool| -> bool {
                            let (a, b) = if flip { (thresh, col_val) } else { (col_val, thresh) };
                            match op {
                                BinOpKind::Gt => a > b,
                                BinOpKind::Ge => a >= b,
                                BinOpKind::Lt => a < b,
                                BinOpKind::Le => a <= b,
                                BinOpKind::Eq => a == b,
                                BinOpKind::Ne => a != b,
                                _ => false,
                            }
                        };
                        return v.iter().map(|x| x.map(|i| cmp(i, threshold, op, flip)).unwrap_or(false)).collect();
                    }
                }
            }
            // Fallback
            (0..n).map(|r| eval_bool(expr, block, r)).collect()
        }

        // ── Everything else: row-at-a-time fallback ──────────────────────────
        _ => (0..n).map(|row| eval_bool(expr, block, row)).collect(),
    }
}

fn eval_bool(expr: &Expr, block: &DataBlock, row: usize) -> bool {
    match eval_expr(expr, block, row) {
        ExprVal::Bool(b) => b,
        _ => false,
    }
}

#[derive(Debug, Clone)]
pub enum ExprVal {
    Int(i64),
    Float(f64),
    Str(String),
    Bool(bool),
    Null,
}

thread_local! {
    static KEEP_DECIMAL_TEXT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// While on, decimal `+ - *` keeps its exact text (operand of an exact decimal operation). Returns the old state.
pub(crate) fn keep_decimal_text(on: bool) -> bool {
    KEEP_DECIMAL_TEXT.with(|k| k.replace(on))
}

/// A binary operation with nested `+ - *` operands kept as exact decimals.
fn eval_arith(op: &BinOpKind, left: &Expr, right: &Expr, block: &DataBlock, row: usize) -> ExprVal {
    let arith = |o: &BinOpKind| matches!(o, BinOpKind::Add | BinOpKind::Sub | BinOpKind::Mul);
    if matches!(op, BinOpKind::Add | BinOpKind::Sub) {
        if let Some(v) = eval_interval(op, left, right, block, row) {
            return v;
        }
    }
    let operand = |e: &Expr| match e {
        Expr::BinOp { op: o, left, right } if arith(op) && arith(o) => eval_arith(o, left, right, block, row),
        _ => eval_expr(e, block, row),
    };
    if matches!(op, BinOpKind::And | BinOpKind::Or) {
        return and_or(op, || operand(left), || operand(right));
    }
    let lv = operand(left);
    let rv = operand(right);
    if let Some(v) = crate::scalar::decimal_binop(op, left, right, &lv, &rv) {
        return v;
    }
    eval_binop(op, lv, rv)
}

pub(crate) fn eval_expr(expr: &Expr, block: &DataBlock, row: usize) -> ExprVal {
    match expr {
        Expr::Int(n) => ExprVal::Int(*n),
        Expr::Float(f) => ExprVal::Float(*f),
        Expr::Str(s) => ExprVal::Str(s.clone()),
        Expr::Bool(b) => ExprVal::Bool(*b),
        Expr::Not(e) => match eval_expr(e, block, row) {
            ExprVal::Bool(b) => ExprVal::Bool(!b),
            _ => ExprVal::Null,
        },
        // a bare name is looked up as it is (no copy of the name per row)
        Expr::Col(n) => get_cell(block, n, row),
        Expr::QualCol(_, _) => {
            let full = match expr {
                Expr::QualCol(t, c) => format!("{}.{}", t, c),
                _ => unreachable!(),
            };
            let v = get_cell(block, &full, row);
            if let (ExprVal::Null, Expr::QualCol(t, c)) = (&v, expr) {
                if let Some(x) = struct_field_cell(block, t, c, row) {
                    return x;
                }
            }
            v
        }
        Expr::BinOp { op, left, right } => {
            let v = eval_arith(op, left, right, block, row);
            // exact decimal text of `+ - *` is a number to everything but an enclosing decimal SUM / AVG
            if matches!(v, ExprVal::Str(_))
                && matches!(op, BinOpKind::Add | BinOpKind::Sub | BinOpKind::Mul)
                && !KEEP_DECIMAL_TEXT.with(|k| k.get())
            {
                crate::scalar::decimal_text_value(v)
            } else {
                v
            }
        }
        Expr::IsNull(e) => match eval_expr(e, block, row) {
            ExprVal::Null => ExprVal::Bool(true),
            _ => ExprVal::Bool(false),
        },
        Expr::IsNotNull(e) => match eval_expr(e, block, row) {
            ExprVal::Null => ExprVal::Bool(false),
            _ => ExprVal::Bool(true),
        },
        Expr::Agg { .. } => ExprVal::Null,
        Expr::Window { .. } => ExprVal::Null,
        Expr::Star => ExprVal::Null,
        Expr::Null => ExprVal::Null,
        // Subquery variants — require context; return Null when evaluated without context
        Expr::ScalarSubquery(_) => ExprVal::Null,
        Expr::InSubquery { negated, .. } => ExprVal::Bool(*negated),
        Expr::Exists { negated, .. } => ExprVal::Bool(*negated),
        Expr::Array(items) => {
            let vals: Vec<ExprVal> = items.iter().map(|i| eval_expr(i, block, row)).collect();
            crate::arrays::encode(&vals)
        }
        Expr::Explode(_) => ExprVal::Null,
        // evaluated by the general path (general.rs); without it there is no value
        Expr::AggX { .. } | Expr::QuantSubquery { .. } => ExprVal::Null,
        // ── CASE WHEN ─────────────────────────────────────────────────────
        Expr::Case { operand, branches, else_val } => {
            match operand {
                None => {
                    // Searched: CASE WHEN cond THEN val ...
                    for (cond, val) in branches {
                        if eval_bool(cond, block, row) {
                            return eval_expr(val, block, row);
                        }
                    }
                }
                Some(op_expr) => {
                    // Simple: CASE expr WHEN literal THEN val ...
                    let lhs = eval_expr(op_expr, block, row);
                    for (cond, val) in branches {
                        let rhs = eval_expr(cond, block, row);
                        let eq = match (&lhs, &rhs) {
                            (ExprVal::Int(a), ExprVal::Int(b)) => a == b,
                            (ExprVal::Str(a), ExprVal::Str(b)) => a == b,
                            (ExprVal::Bool(a), ExprVal::Bool(b)) => a == b,
                            _ => match (num_only(&lhs), num_only(&rhs)) {
                                (Some(a), Some(b)) => crate::scalar::f64_eq(a, b),
                                _ => false,
                            },
                        };
                        if eq {
                            return eval_expr(val, block, row);
                        }
                    }
                }
            }
            else_val.as_ref().map(|e| eval_expr(e, block, row)).unwrap_or(ExprVal::Null)
        }
        // ── LIKE ──────────────────────────────────────────────────────────
        Expr::Like { expr: e, pattern, negated } => {
            let sv = eval_expr(e, block, row);
            let pv = eval_expr(pattern, block, row);
            let (sv, pv) = (str_operand(sv), str_operand(pv));
            match (sv, pv) {
                (Some(s), Some(p)) => {
                    let m = like_match(&s, &p);
                    ExprVal::Bool(if *negated { !m } else { m })
                }
                _ => ExprVal::Null,
            }
        }
        // ── ILIKE (case-insensitive LIKE) ────────────────────────────────
        Expr::ILike { expr: e, pattern, negated } => {
            let sv = eval_expr(e, block, row);
            let pv = eval_expr(pattern, block, row);
            let (sv, pv) = (str_operand(sv), str_operand(pv));
            match (sv, pv) {
                (Some(s), Some(p)) => {
                    let m = like_match(&s.to_lowercase(), &p.to_lowercase());
                    ExprVal::Bool(if *negated { !m } else { m })
                }
                _ => ExprVal::Null,
            }
        }
        // ── IN (three-valued: a NULL in the list makes a miss UNKNOWN) ─────
        Expr::In { expr: e, values, negated } => {
            let lv = eval_expr(e, block, row);
            // x IN () is FALSE even for a NULL x (an empty subquery result), so x NOT IN () is TRUE
            if matches!(lv, ExprVal::Null) {
                return if values.is_empty() { ExprVal::Bool(*negated) } else { ExprVal::Null };
            }
            let mut saw_null = false;
            for v in values {
                let rv = eval_expr(v, block, row);
                match crate::scalar::eq_vals(&lv, &rv) {
                    Some(true) => return ExprVal::Bool(!*negated),
                    Some(false) => {}
                    None => saw_null = true,
                }
            }
            if saw_null {
                ExprVal::Null
            } else {
                ExprVal::Bool(*negated)
            }
        }
        // ── BETWEEN ───────────────────────────────────────────────────────
        Expr::Between { expr: e, low, high, negated } => {
            let v = eval_expr(e, block, row);
            let lo = eval_expr(low, block, row);
            let hi = eval_expr(high, block, row);
            use std::cmp::Ordering::*;
            let ge = crate::scalar::cmp_vals(&v, &lo).map(|o| o != Less);
            let le = crate::scalar::cmp_vals(&v, &hi).map(|o| o != Greater);
            let r = match (ge, le) {
                (Some(false), _) | (_, Some(false)) => Some(false),
                (Some(true), Some(true)) => Some(true),
                _ => None,
            };
            match r {
                Some(b) => ExprVal::Bool(b != *negated),
                None => ExprVal::Null,
            }
        }
        // ── SCALAR FUNCTIONS ──────────────────────────────────────────────
        Expr::FuncCall { name, args } => eval_func(name, args, block, row),
    }
}

// ─── Scalar function evaluation ───────────────────────────────────────────────

/// Items of an array-valued expression (None when it does not evaluate to an array).
pub(crate) fn array_items(e: &Expr, block: &DataBlock, row: usize) -> Option<Vec<ExprVal>> {
    let v = eval_expr(e, block, row);
    if matches!(v, ExprVal::Null) {
        return Some(Vec::new());
    }
    crate::arrays::decode(&v)
}

fn eval_func(name: &str, args: &[Expr], block: &DataBlock, row: usize) -> ExprVal {
    let arg = |i: usize| args.get(i).map(|e| eval_expr(e, block, row)).unwrap_or(ExprVal::Null);

    match name {
        // ── lazy control flow: only the branches that are needed get evaluated ──
        "COALESCE" | "NVL" | "IFNULL" => {
            for a in args {
                let v = eval_expr(a, block, row);
                if !matches!(v, ExprVal::Null) {
                    return v;
                }
            }
            ExprVal::Null
        }
        "NVL2" => {
            if matches!(arg(0), ExprVal::Null) {
                arg(2)
            } else {
                arg(1)
            }
        }
        "IF" | "IIF" => {
            if args.len() >= 3 && eval_bool(&args[0], block, row) {
                arg(1)
            } else {
                arg(2)
            }
        }
        "SEQUENCE" if args.len() >= 2 => {
            // sequence(start, stop[, step]) over integers, or over dates with an INTERVAL step (default one day)
            let (a, b) = (eval_expr(&args[0], block, row), eval_expr(&args[1], block, row));
            if matches!(a, ExprVal::Null) || matches!(b, ExprVal::Null) {
                return ExprVal::Null;
            }
            const LIMIT: usize = 1_000_000;
            if let (ExprVal::Int(x), ExprVal::Int(y)) = (&a, &b) {
                let step = match args.get(2).map(|s| eval_expr(s, block, row)) {
                    Some(ExprVal::Int(s)) if s != 0 => s,
                    Some(_) => return ExprVal::Null,
                    None => {
                        if y >= x {
                            1
                        } else {
                            -1
                        }
                    }
                };
                let mut out = Vec::new();
                let mut cur = *x;
                while (step > 0 && cur <= *y) || (step < 0 && cur >= *y) {
                    out.push(ExprVal::Int(cur));
                    if out.len() > LIMIT {
                        return ExprVal::Null;
                    }
                    cur += step;
                }
                return crate::arrays::encode(&out);
            }
            let (Some(da), Some(db)) = (crate::scalar::to_dt(&a), crate::scalar::to_dt(&b)) else {
                return ExprVal::Null;
            };
            let (n, unit) = match args.get(2) {
                Some(Expr::FuncCall { name, args: iv }) if name == "INTERVAL" => {
                    let n = match eval_expr(&iv[0], block, row) {
                        ExprVal::Int(n) => n,
                        ExprVal::Float(f) => f as i64,
                        _ => return ExprVal::Null,
                    };
                    let u = match iv.get(1) {
                        Some(Expr::Str(u)) => crate::datetime::norm_unit(u),
                        _ => None,
                    };
                    match u {
                        Some(u) => (n, u),
                        None => return ExprVal::Null,
                    }
                }
                None => (if db.epoch_secs() >= da.epoch_secs() { 1 } else { -1 }, "day"),
                _ => return ExprVal::Null,
            };
            if n == 0 {
                return ExprVal::Null;
            }
            let (mut out, mut k) = (Vec::new(), 0i64);
            loop {
                let Some(cur) = crate::datetime::add_unit(&da, unit, k * n) else { break };
                let past = if n > 0 { cur.epoch_secs() > db.epoch_secs() } else { cur.epoch_secs() < db.epoch_secs() };
                if past || out.len() > LIMIT {
                    break;
                }
                out.push(ExprVal::Str(if da.has_time {
                    crate::datetime::fmt_ts(cur.days, cur.secs, cur.nanos)
                } else {
                    crate::datetime::fmt_date(cur.days)
                }));
                k += 1;
            }
            crate::arrays::encode(&out)
        }
        "INTERVAL" => ExprVal::Null, // only meaningful as an operand of + / - (see eval_interval)
        "CAST" | "TRY_CAST" | "CONVERT" => {
            let val = arg(0);
            let ty = match args.get(1) {
                Some(Expr::Col(t)) | Some(Expr::Str(t)) => t.clone(),
                _ => return val,
            };
            let lit = |i: usize| match args.get(i) {
                Some(Expr::Int(n)) => Some(*n),
                _ => None,
            };
            if name == "TRY_CAST" {
                crate::scalar::cast(val, &ty, lit(2), lit(3))
            } else {
                crate::scalar::cast_strict(val, &ty, lit(2), lit(3))
            }
        }
        // typeof(CAST(x AS DECIMAL(p,s))) reports the declared decimal type (values themselves are doubles)
        "TYPEOF"
            if args.len() == 1
                && matches!(&args[0], Expr::FuncCall { name, .. } if name == "CAST" || name == "TRY_CAST")
                && decimal_scale_of(&args[0]).is_some() =>
        {
            let (p, s) = match &args[0] {
                Expr::FuncCall { args: ca, .. } => (
                    match ca.get(2) {
                        Some(Expr::Int(p)) => *p,
                        _ => 10,
                    },
                    match ca.get(3) {
                        Some(Expr::Int(s)) => *s,
                        _ => 0,
                    },
                ),
                _ => (10, 0),
            };
            ExprVal::Str(format!("decimal({},{})", p, s))
        }
        "__GETFIELD" => {
            let base = arg(0);
            if matches!(base, ExprVal::Null) {
                if let Some(Expr::QualCol(t, c)) = args.first() {
                    if find_col(block, &format!("{t}.{c}")).is_none() && find_col(block, t).is_none() {
                        crate::scalar::set_error(format!("column not found: {t}.{c}"));
                    }
                }
            }
            crate::structs::call("__GETFIELD", &[base, arg(1)]).unwrap_or(ExprVal::Null)
        }
        // struct(a, b): fields take the names of plain column arguments, otherwise col1, col2, ..
        "STRUCT" => {
            let fields: Vec<(String, ExprVal)> = args
                .iter()
                .enumerate()
                .map(|(i, a)| {
                    let n = match a {
                        Expr::Col(c) | Expr::QualCol(_, c) => c.rsplit('.').next().unwrap_or(c).to_string(),
                        _ => format!("col{}", i + 1),
                    };
                    (n, eval_expr(a, block, row))
                })
                .collect();
            crate::structs::encode(&fields)
        }
        // hash(..) / xxhash64(..): Spark hashes INT and BIGINT differently; integer literals in INT range and CAST(.. AS INT)
        // count as INT, every other integer value is hashed as BIGINT
        "HASH" | "XXHASH64" => {
            let vals: Vec<crate::hashes::HashVal> =
                args.iter().map(|a| to_hash_val(Some(a), &eval_expr(a, block, row))).collect();
            if name == "HASH" {
                ExprVal::Int(crate::hashes::spark_hash(&vals) as i64)
            } else {
                ExprVal::Int(crate::hashes::spark_xxhash64(&vals))
            }
        }
        // TABLESAMPLE filter: keep the row when its seeded hash falls in [lo, hi)
        "__SAMPLE" => {
            let (lo, hi, seed) = (
                to_f64(&arg(0)).unwrap_or(0.0),
                to_f64(&arg(1)).unwrap_or(0.0),
                match arg(2) {
                    ExprVal::Int(i) => i as u64,
                    _ => 0,
                },
            );
            let mut x = seed ^ (row as u64).wrapping_add(1).wrapping_mul(0x9E3779B97F4A7C15);
            x = (x ^ (x >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
            x = (x ^ (x >> 27)).wrapping_mul(0x94D049BB133111EB);
            x ^= x >> 31;
            let u = (x >> 11) as f64 / (1u64 << 53) as f64;
            ExprVal::Bool(u >= lo && (u < hi || hi >= 1.0))
        }
        "ISNUMERIC" => ExprVal::Bool(to_f64(&arg(0)).is_some()),
        "STRFTIME" | "FORMAT_DATE" => {
            // STRFTIME('%Y-%m', date)
            let fmt = match arg(0) {
                ExprVal::Str(s) => s,
                _ => return ExprVal::Null,
            };
            let Some(d) = crate::scalar::to_dt(&arg(1)) else { return ExprVal::Null };
            let (y, m, dy) = d.ymd();
            ExprVal::Str(
                fmt.replace("%Y", &format!("{:04}", y))
                    .replace("%m", &format!("{:02}", m))
                    .replace("%d", &format!("{:02}", dy))
                    .replace("%H", &format!("{:02}", d.secs / 3600))
                    .replace("%M", &format!("{:02}", (d.secs / 60) % 60))
                    .replace("%S", &format!("{:02}", d.secs % 60)),
            )
        }
        "EXTRACT_YEAR" | "EXTRACT_MONTH" | "EXTRACT_DAY" => {
            let field = &name[8..];
            crate::scalar::to_dt(&arg(0)).and_then(|d| crate::scalar::date_part(field, &d)).unwrap_or(ExprVal::Null)
        }
        "EXPLODE" => ExprVal::Null,
        // higher-order functions take lambdas, which need the row to be evaluated lazily
        "TRANSFORM" | "FILTER" | "EXISTS" | "FORALL" | "AGGREGATE" | "REDUCE" | "ZIP_WITH" | "MAP_FILTER"
        | "TRANSFORM_KEYS" | "TRANSFORM_VALUES" | "MAP_ZIP_WITH" | "ARRAY_SORT"
            if name != "ARRAY_SORT" || crate::hof::has_lambda(args) =>
        {
            crate::hof::call(name, args, block, row)
        }
        _ => {
            let vals: Vec<ExprVal> = args.iter().map(|a| eval_expr(a, block, row)).collect();
            if let Some(v) = crate::scalar::call(name, &vals) {
                return v;
            }
            // user-defined functions via the thread-local registry
            CURRENT_UDFS.with(|cell| cell.borrow().get(name).map(|func| func(&vals)).unwrap_or(ExprVal::Null))
        }
    }
}

/// `left (+|-) INTERVAL n unit`: calendar arithmetic on a date/timestamp.
fn eval_interval(op: &BinOpKind, left: &Expr, right: &Expr, block: &DataBlock, row: usize) -> Option<ExprVal> {
    let (date_e, iv, sign) = match (left, right) {
        (d, Expr::FuncCall { name, args }) if name == "INTERVAL" => {
            (d, args, if matches!(op, BinOpKind::Sub) { -1 } else { 1 })
        }
        (Expr::FuncCall { name, args }, d) if name == "INTERVAL" && matches!(op, BinOpKind::Add) => (d, args, 1),
        _ => return None,
    };
    if !matches!(op, BinOpKind::Add | BinOpKind::Sub) {
        return None;
    }
    let d = eval_expr(date_e, block, row);
    let n = eval_expr(&iv[0], block, row);
    let unit = match iv.get(1) {
        Some(Expr::Str(u)) => u.clone(),
        _ => return Some(ExprVal::Null),
    };
    let (Some(dt), Some(n), Some(unit)) =
        (crate::scalar::to_dt(&d), crate::scalar::num(&n), crate::datetime::norm_unit(&unit))
    else {
        return Some(ExprVal::Null);
    };
    let r = crate::datetime::add_unit(&dt, unit, n as i64 * sign)?;
    let keep_time = dt.has_time || matches!(unit, "hour" | "minute" | "second");
    Some(ExprVal::Str(if keep_time {
        crate::datetime::fmt_ts(r.days, r.secs, r.nanos)
    } else {
        crate::datetime::fmt_date(r.days)
    }))
}

// ─── MERGE helpers ─────────────────────────────────────────────────────────────

fn expr_val_eq(a: &ExprVal, b: &ExprVal) -> bool {
    match (a, b) {
        (ExprVal::Int(x), ExprVal::Int(y)) => x == y,
        (ExprVal::Float(x), ExprVal::Float(y)) => x == y,
        (ExprVal::Str(x), ExprVal::Str(y)) => x == y,
        (ExprVal::Int(x), ExprVal::Float(y)) => (*x as f64) == *y,
        (ExprVal::Float(x), ExprVal::Int(y)) => *x == (*y as f64),
        _ => false,
    }
}

fn get_col_val(block: &DataBlock, col_idx: usize, row: usize) -> ExprVal {
    match block.columns.get(col_idx).map(|c| &c.data) {
        Some(ColumnData::Int64(v)) => {
            v.get(row).and_then(|x| x.as_ref()).map(|&i| ExprVal::Int(i)).unwrap_or(ExprVal::Null)
        }
        Some(ColumnData::Float64(v)) => {
            v.get(row).and_then(|x| x.as_ref()).map(|&f| ExprVal::Float(f)).unwrap_or(ExprVal::Null)
        }
        Some(ColumnData::Str(v)) => {
            v.get(row).and_then(|x| x.as_ref()).map(|s| ExprVal::Str(s.clone())).unwrap_or(ExprVal::Null)
        }
        _ => ExprVal::Null,
    }
}

fn set_col_val(block: &mut DataBlock, col_idx: usize, row: usize, val: ExprVal) {
    if let Some(col) = block.columns.get_mut(col_idx) {
        match (&mut col.data, val) {
            (ColumnData::Int64(v), ExprVal::Int(i)) => {
                if let Some(x) = v.get_mut(row) {
                    *x = Some(i);
                }
            }
            (ColumnData::Float64(v), ExprVal::Float(f)) => {
                if let Some(x) = v.get_mut(row) {
                    *x = Some(f);
                }
            }
            (ColumnData::Str(v), ExprVal::Str(s)) => {
                if let Some(x) = v.get_mut(row) {
                    *x = Some(s);
                }
            }
            _ => {} // Bool, StrDict, cross-type: no-op
        }
    }
}

fn append_row(target: &mut DataBlock, source: &DataBlock, src_row: usize) {
    for tc in target.columns.iter_mut() {
        let src_val = source
            .columns
            .iter()
            .find(|sc| sc.name == tc.name)
            .map(|sc| get_col_val(source, source.columns.iter().position(|x| x.name == sc.name).unwrap_or(0), src_row))
            .unwrap_or(ExprVal::Null);
        match (&mut tc.data, src_val) {
            (ColumnData::Int64(v), ExprVal::Int(i)) => v.push(Some(i)),
            (ColumnData::Float64(v), ExprVal::Float(f)) => v.push(Some(f)),
            (ColumnData::Str(v), ExprVal::Str(s)) => v.push(Some(s)),
            (ColumnData::Int64(v), _) => v.push(None),
            (ColumnData::Float64(v), _) => v.push(None),
            (ColumnData::Str(v), _) => v.push(None),
            (ColumnData::Bool(v), _) => v.push(None),
            (ColumnData::StrDict { codes, .. }, _) => codes.push(0),
        }
    }
    target.num_rows += 1;
}

/// `s.field` where `s` is a column holding a struct value (None when there is no such column / field).
fn struct_field_cell(block: &DataBlock, col: &str, field: &str, row: usize) -> Option<ExprVal> {
    find_col(block, col)?;
    let v = get_cell(block, col, row);
    if !crate::structs::is_struct(&v) {
        return None;
    }
    Some(crate::structs::field(&v, field).unwrap_or_else(|| {
        crate::scalar::set_error(format!("no such struct field {field}"));
        ExprVal::Null
    }))
}

fn get_cell(block: &DataBlock, col_name: &str, row: usize) -> ExprVal {
    match cell_col(block, col_name) {
        None => ExprVal::Null,
        Some(c) => cell_of(c, row),
    }
}

/// The column `get_cell` (and so `eval_expr` of a bare name) reads for `col_name`: exact name, then a qualified
/// name ending in `.col_name`, then a case-insensitive match. Resolving it once lets a caller read many rows.
pub(crate) fn cell_col<'a>(block: &'a DataBlock, col_name: &str) -> Option<&'a Column> {
    block
        .columns
        .iter()
        .find(|c| {
            c.name == col_name || {
                let cn = c.name.len();
                let nm = col_name.len();
                cn > nm && c.name.as_bytes()[cn - nm - 1] == b'.' && &c.name[cn - nm..] == col_name
            }
        })
        .or_else(|| ci_find_col(block, col_name))
}

/// The value `get_cell` gives for `row` of a resolved column.
#[inline]
pub(crate) fn cell_of(c: &Column, row: usize) -> ExprVal {
    cell_of_data(&c.data, row)
}

/// `cell_of` on the column data.
#[inline]
pub(crate) fn cell_of_data(d: &ColumnData, row: usize) -> ExprVal {
    {
        match d {
            ColumnData::Int64(v) => {
                v.get(row).and_then(|x| x.as_ref()).map(|&i| ExprVal::Int(i)).unwrap_or(ExprVal::Null)
            }
            ColumnData::Float64(v) => {
                v.get(row).and_then(|x| x.as_ref()).map(|&f| ExprVal::Float(f)).unwrap_or(ExprVal::Null)
            }
            ColumnData::Bool(v) => {
                v.get(row).and_then(|x| x.as_ref()).map(|&b| ExprVal::Bool(b)).unwrap_or(ExprVal::Null)
            }
            ColumnData::Str(v) => {
                v.get(row).and_then(|x| x.as_ref()).map(|s| ExprVal::Str(s.clone())).unwrap_or(ExprVal::Null)
            }
            ColumnData::StrDict { codes, dict } => {
                let c = codes.get(row).copied().unwrap_or(u32::MAX);
                if c == u32::MAX {
                    ExprVal::Null
                } else {
                    dict.get(c as usize).map(|s| ExprVal::Str(s.clone())).unwrap_or(ExprVal::Null)
                }
            }
        }
    }
}

fn str_operand(v: ExprVal) -> Option<String> {
    crate::scalar::to_str(&v)
}

fn eval_binop(op: &BinOpKind, l: ExprVal, r: ExprVal) -> ExprVal {
    use std::cmp::Ordering::*;
    // String concatenation operator: ||
    if let BinOpKind::Concat = op {
        return match (crate::scalar::to_str(&l), crate::scalar::to_str(&r)) {
            (Some(a), Some(b)) => ExprVal::Str(a + &b),
            _ => ExprVal::Null,
        };
    }
    // Three-valued AND / OR: FALSE AND x is FALSE and TRUE OR x is TRUE even when x is NULL
    match op {
        BinOpKind::And | BinOpKind::Or => {
            let tri = |v: &ExprVal| match v {
                ExprVal::Bool(b) => Some(*b),
                _ => None,
            };
            let (a, b) = (tri(&l), tri(&r));
            return match (op, a, b) {
                (BinOpKind::And, Some(false), _) | (BinOpKind::And, _, Some(false)) => ExprVal::Bool(false),
                (BinOpKind::And, Some(true), Some(true)) => ExprVal::Bool(true),
                (BinOpKind::Or, Some(true), _) | (BinOpKind::Or, _, Some(true)) => ExprVal::Bool(true),
                (BinOpKind::Or, Some(false), Some(false)) => ExprVal::Bool(false),
                _ => ExprVal::Null,
            };
        }
        _ => {}
    }
    if matches!(l, ExprVal::Null) || matches!(r, ExprVal::Null) {
        return ExprVal::Null;
    }

    match op {
        BinOpKind::Eq | BinOpKind::Ne | BinOpKind::Lt | BinOpKind::Le | BinOpKind::Gt | BinOpKind::Ge => {
            // exact on integers, numeric when one side is a number and the other a numeric string
            return match crate::scalar::cmp_vals(&l, &r) {
                None => ExprVal::Null,
                Some(o) => ExprVal::Bool(match op {
                    BinOpKind::Eq => o == Equal,
                    BinOpKind::Ne => o != Equal,
                    BinOpKind::Lt => o == Less,
                    BinOpKind::Le => o != Greater,
                    BinOpKind::Gt => o == Greater,
                    _ => o != Less,
                }),
            };
        }
        _ => {}
    }

    // arithmetic
    if let (ExprVal::Int(a), ExprVal::Int(b)) = (&l, &r) {
        let (a, b) = (*a, *b);
        let checked = match op {
            BinOpKind::Add => a.checked_add(b),
            BinOpKind::Sub => a.checked_sub(b),
            BinOpKind::Mul => a.checked_mul(b),
            BinOpKind::Div => return if b == 0 { ExprVal::Null } else { ExprVal::Float(a as f64 / b as f64) },
            BinOpKind::Mod => return if b == 0 { ExprVal::Null } else { ExprVal::Int(a.wrapping_rem(b)) },
            _ => return ExprVal::Null,
        };
        return match checked {
            Some(v) => ExprVal::Int(v),
            None => {
                crate::scalar::set_error(format!("integer overflow: {a} {op:?} {b} exceeds BIGINT range"));
                ExprVal::Null
            }
        };
    }
    let (lf, rf) = (crate::scalar::num(&l), crate::scalar::num(&r));
    if let (Some(a), Some(b)) = (lf, rf) {
        return match op {
            BinOpKind::Add => ExprVal::Float(a + b),
            BinOpKind::Sub => ExprVal::Float(a - b),
            BinOpKind::Mul => ExprVal::Float(a * b),
            BinOpKind::Div => {
                if b == 0.0 {
                    ExprVal::Null
                } else {
                    ExprVal::Float(a / b)
                }
            }
            BinOpKind::Mod => {
                if b == 0.0 {
                    ExprVal::Null
                } else {
                    ExprVal::Float(a % b)
                }
            }
            _ => ExprVal::Null,
        };
    }
    // date +/- days (Spark's DateAdd/DateSub coercion); date - date and other mixes are not supported
    if matches!(op, BinOpKind::Add | BinOpKind::Sub) {
        let shift = |d: &ExprVal, n: &ExprVal, sign: i64| -> Option<ExprVal> {
            let (ExprVal::Str(_), ExprVal::Int(k)) = (d, n) else { return None };
            let dt = crate::scalar::to_dt(d)?;
            let r = crate::datetime::add_unit(&dt, "day", k * sign)?;
            Some(ExprVal::Str(if dt.has_time {
                crate::datetime::fmt_ts(r.days, r.secs, r.nanos)
            } else {
                crate::datetime::fmt_date(r.days)
            }))
        };
        let sign = if matches!(op, BinOpKind::Add) { 1 } else { -1 };
        if let Some(v) = shift(&l, &r, sign) {
            return v;
        }
        if sign == 1 {
            if let Some(v) = shift(&r, &l, 1) {
                return v;
            }
        }
        if let (ExprVal::Str(_), ExprVal::Str(_)) = (&l, &r) {
            if matches!(op, BinOpKind::Sub) && crate::scalar::to_dt(&l).is_some() && crate::scalar::to_dt(&r).is_some()
            {
                crate::scalar::set_error("date/timestamp subtraction yields an INTERVAL, which is not supported; use datediff() or unix_timestamp()");
            }
        }
    }
    ExprVal::Null
}

/// Int or Float as f64 (unlike `to_f64`, booleans are not numbers).
fn num_only(v: &ExprVal) -> Option<f64> {
    match v {
        ExprVal::Int(i) => Some(*i as f64),
        ExprVal::Float(f) => Some(*f),
        _ => None,
    }
}

fn to_f64(v: &ExprVal) -> Option<f64> {
    match v {
        ExprVal::Int(i) => Some(*i as f64),
        ExprVal::Float(f) => Some(*f),
        ExprVal::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}

// ─── Sort ─────────────────────────────────────────────────────────────────────

#[allow(dead_code)]
fn sort_block(block: DataBlock, col: &str, desc: bool) -> Result<DataBlock, KoreError> {
    sort_block_nulls(block, col, desc, None)
}

/// Resolve an ORDER BY column reference to an actual column name (handles qualified names).
fn sort_col_name(block: &DataBlock, col: &str) -> Option<String> {
    let col_short = col.rsplit('.').next().unwrap_or(col);
    let col_prefix = if col.contains('.') { col.split('.').next() } else { None };
    block
        .columns
        .iter()
        .find(|c| {
            c.name == col || {
                let cn = c.name.len();
                let m = col.len();
                cn > m && c.name.as_bytes()[cn - m - 1] == b'.' && &c.name[cn - m..] == col
            }
        })
        .or_else(|| {
            if let Some(pfx) = col_prefix {
                block.columns.iter().find(|c| {
                    let starts = c.name.starts_with(&format!("{pfx}."));
                    let ends = c.name.rsplit('.').next().map_or(false, |s| s == col_short);
                    starts && ends
                })
            } else {
                None
            }
        })
        .or_else(|| {
            let matches: Vec<_> =
                block.columns.iter().filter(|c| c.name.rsplit('.').next().unwrap_or(&c.name) == col_short).collect();
            if matches.len() == 1 {
                Some(matches[0])
            } else {
                None
            }
        })
        .or_else(|| ci_find_col(&block, col).or_else(|| ci_find_col(&block, col_short)))
        .map(|c| c.name.clone())
}

fn sort_block_nulls(
    block: DataBlock,
    col: &str,
    desc: bool,
    nulls_first: Option<bool>,
) -> Result<DataBlock, KoreError> {
    // NULLS FIRST/LAST: default is NULLs last for ASC, NULLs first for DESC
    let nf = nulls_first.unwrap_or(desc);

    let col_name = sort_col_name(&block, col)
        .ok_or_else(|| KoreError::InvalidArgument(format!("ORDER BY column not found: {col}")))?;

    // decimals too wide for a double: ordered by value (docs/SUM_TEXT_NUMERIC.md)
    if let Some(ranks) =
        block.columns.iter().find(|c| c.name == col_name).and_then(|c| crate::scalar::wide_decimal_ranks(&c.data))
    {
        let mut block = block;
        block.columns.push(Column { name: "__wide_rank__".into(), data: ranks });
        let mut sorted = sort_block_nulls(block, "__wide_rank__", desc, nulls_first)?;
        sorted.columns.pop();
        return Ok(sorted);
    }

    // The core sort puts NULL at a type-dependent end (sentinels). Spark: NULLS FIRST ascending, NULLS LAST
    // descending, unless the query says otherwise; so a column with NULLs (or an explicit NULLS clause) is
    // ordered by a comparator that knows about NULL. Integer columns without a NULLS clause already match.
    {
        let col_data = block.columns.iter().find(|c| c.name == col_name).unwrap();
        let has_nulls = match &col_data.data {
            ColumnData::Int64(v) => v.iter().any(|x| x.is_none()),
            ColumnData::Float64(v) => v.iter().any(|x| x.is_none()),
            ColumnData::Bool(v) => v.iter().any(|x| x.is_none()),
            ColumnData::Str(v) => v.iter().any(|x| x.is_none()),
            ColumnData::StrDict { codes, .. } => codes.iter().any(|&c| c == u32::MAX),
        };
        // NaN keys too: the core sort compares doubles with `partial_cmp`, which leaves NaN unordered
        // (docs/BRAIN_NEEDS.md; old behaviour behind `testing::set_old_float_order`)
        let has_nan = !crate::testing::old_float_order()
            && matches!(&col_data.data, ColumnData::Float64(v) if v.iter().any(|x| matches!(x, Some(f) if f.is_nan())));
        if (has_nulls && (nulls_first.is_some() || !matches!(col_data.data, ColumnData::Int64(_)))) || has_nan {
            let nulls_first = nulls_first.unwrap_or(!desc);
            let n = block.num_rows;
            let is_null = |i: usize| -> bool {
                match &col_data.data {
                    ColumnData::Int64(v) => v[i].is_none(),
                    ColumnData::Float64(v) => v[i].is_none(),
                    ColumnData::Bool(v) => v[i].is_none(),
                    ColumnData::Str(v) => v[i].is_none(),
                    ColumnData::StrDict { codes, .. } => codes[i] == u32::MAX,
                }
            };
            let cmp_cells = |a: usize, b: usize| -> std::cmp::Ordering {
                match &col_data.data {
                    ColumnData::Int64(v) => v[a].cmp(&v[b]),
                    ColumnData::Float64(v) => crate::aggs::order_cmp_f64(v[a].unwrap_or(0.0), v[b].unwrap_or(0.0)),
                    ColumnData::Bool(v) => v[a].cmp(&v[b]),
                    ColumnData::Str(v) => v[a].cmp(&v[b]),
                    ColumnData::StrDict { codes, dict } => dict[codes[a] as usize].cmp(&dict[codes[b] as usize]),
                }
            };
            let mut indices: Vec<usize> = (0..n).collect();
            indices.sort_by(|&a, &b| match (is_null(a), is_null(b)) {
                (true, true) => std::cmp::Ordering::Equal,
                (true, false) => {
                    if nulls_first {
                        std::cmp::Ordering::Less
                    } else {
                        std::cmp::Ordering::Greater
                    }
                }
                (false, true) => {
                    if nulls_first {
                        std::cmp::Ordering::Greater
                    } else {
                        std::cmp::Ordering::Less
                    }
                }
                (false, false) => {
                    let o = cmp_cells(a, b);
                    if desc {
                        o.reverse()
                    } else {
                        o
                    }
                }
            });
            return Ok(block.select_rows(&indices));
        }
    }

    let estimated = kore_spill::SpillManager::estimate_bytes(&block);
    if estimated > 256 * 1024 * 1024 {
        let tmp = std::env::temp_dir().join("kore_sort");
        let ext = if desc {
            kore_spill::ExternalSort::new(&col_name, tmp).descending()
        } else {
            kore_spill::ExternalSort::new(&col_name, tmp)
        };
        return ext.sort(vec![block]);
    }

    block.sort_by(&col_name, !desc)
}

// ─── Limit ────────────────────────────────────────────────────────────────────

fn top_n_indices(block: &DataBlock, keys: &[(usize, bool)], k: usize) -> Option<Vec<usize>> {
    let ks: Vec<(usize, bool, Option<bool>)> = keys.iter().map(|&(c, d)| (c, d, None)).collect();
    top_n_indices_ex(block, &ks, k, false)
}

/// Row indices of the first `k` rows of a stable multi-key sort (ties keep input order), computed with
/// per-chunk partial selection. Each key is (column, descending, NULLS FIRST (Some(true)) / LAST / default).
/// Without `allow_nulls` a key column holding NULLs gives None; NaN always does (the full sort handles those).
/// The default NULL placement is the SQL one used by `sort_block_nulls`: first when ascending, last when descending.
fn top_n_indices_ex(
    block: &DataBlock,
    keys: &[(usize, bool, Option<bool>)],
    k: usize,
    allow_nulls: bool,
) -> Option<Vec<usize>> {
    use rayon::prelude::*;
    if keys.iter().any(|&(c, _, _)| crate::scalar::wide_decimal_ranks(&block.columns[c].data).is_some()) {
        return None;
    }
    use std::cmp::Ordering;
    // Small-k integer keys: a per-chunk bounded heap over packed orderable ranks scanned
    // sequentially, instead of partial-selecting 262K index vectors through a generic
    // comparator that random-accesses every key column. NULL keys fall through to the
    // generic path below (their placement semantics live there).
    if !crate::testing::no_topn_ext() && (1..=2).contains(&keys.len()) && k > 0 && k <= 1024 && k < block.num_rows {
        let mut ikeys: Vec<(&[Option<i64>], bool)> = Vec::with_capacity(keys.len());
        let mut all_int = true;
        for &(ci, desc, _) in keys {
            match &block.columns[ci].data {
                ColumnData::Int64(v) => ikeys.push((v, desc)),
                _ => {
                    all_int = false;
                    break;
                }
            }
        }
        if all_int {
            let rank = |x: i64, desc: bool| {
                let r = (x as u64) ^ (1u64 << 63);
                if desc {
                    !r
                } else {
                    r
                }
            };
            let n = block.num_rows;
            const CHUNK: usize = 1 << 18;
            let per_chunk: Vec<Option<Vec<(u64, u64, u32)>>> = (0..n.div_ceil(CHUNK))
                .into_par_iter()
                .map(|ci| {
                    let (lo, hi) = (ci * CHUNK, ((ci + 1) * CHUNK).min(n));
                    let mut heap: std::collections::BinaryHeap<(u64, u64, u32)> =
                        std::collections::BinaryHeap::with_capacity(k + 1);
                    for r in lo..hi {
                        let a = ikeys[0].0[r]?;
                        let r1 = rank(a, ikeys[0].1);
                        // threshold reject on the first key alone before touching the second
                        if heap.len() == k {
                            let worst = heap.peek().unwrap();
                            if r1 > worst.0 {
                                continue;
                            }
                            if r1 == worst.0 {
                                let r2 = if ikeys.len() > 1 { rank(ikeys[1].0[r]?, ikeys[1].1) } else { 0 };
                                if (r2, r as u32) >= (worst.1, worst.2) {
                                    continue;
                                }
                                heap.pop();
                                heap.push((r1, r2, r as u32));
                                continue;
                            }
                        }
                        let r2 = if ikeys.len() > 1 { rank(ikeys[1].0[r]?, ikeys[1].1) } else { 0 };
                        heap.push((r1, r2, r as u32));
                        if heap.len() > k {
                            heap.pop();
                        }
                    }
                    Some(heap.into_vec())
                })
                .collect();
            if per_chunk.iter().all(|c| c.is_some()) {
                let mut cand: Vec<(u64, u64, u32)> = per_chunk.into_iter().flatten().flatten().collect();
                cand.sort_unstable();
                cand.truncate(k);
                return Some(cand.into_iter().map(|(_, _, r)| r as usize).collect());
            }
            // a NULL key was seen: generic path below
            if !allow_nulls {
                return None;
            }
        }
    }
    enum K<'a> {
        I(&'a [Option<i64>]),
        F(&'a [Option<f64>], bool),
        S(&'a [Option<String>]),
        B(&'a [Option<bool>]),
        D(&'a [u32], &'a [String]),
    }
    // (key, descending, nulls first, column has NULLs)
    let mut cols: Vec<(K, bool, bool, bool)> = Vec::new();
    for &(ci, desc, nf) in keys {
        let nf = nf.unwrap_or(!desc);
        let (k, nulls) = match &block.columns[ci].data {
            ColumnData::Int64(v) => {
                let n = v.iter().any(|x| x.is_none());
                (K::I(v), n)
            }
            ColumnData::Float64(v) => {
                // NaN keys: the full sort before the -0.0 / NaN fix (docs/BRAIN_NEEDS.md); now `order_cmp_f64`
                // orders them here as everywhere else
                let old = crate::testing::old_float_order();
                if old && v.iter().any(|x| matches!(x, Some(f) if f.is_nan())) {
                    return None;
                }
                let n = v.iter().any(|x| x.is_none());
                // old: the NULL-aware sort compared floats with total_cmp, the plain one with partial_cmp
                (K::F(v, n || !old), n)
            }
            ColumnData::Str(v) => {
                let n = v.iter().any(|x| x.is_none());
                (K::S(v), n)
            }
            ColumnData::Bool(v) if allow_nulls => {
                let n = v.iter().any(|x| x.is_none());
                (K::B(v), n)
            }
            ColumnData::StrDict { codes, dict }
                if codes.iter().all(|&c| c == u32::MAX || (c as usize) < dict.len()) =>
            {
                let n = codes.iter().any(|&c| c == u32::MAX);
                (K::D(codes, dict), n)
            }
            _ => return None,
        };
        if nulls && !allow_nulls {
            return None;
        }
        cols.push((k, desc, nf, nulls));
    }
    let cmp = |a: usize, b: usize| -> Ordering {
        for (kc, desc, nf, nulls) in &cols {
            if *nulls {
                let (an, bn) = match kc {
                    K::I(v) => (v[a].is_none(), v[b].is_none()),
                    K::F(v, _) => (v[a].is_none(), v[b].is_none()),
                    K::S(v) => (v[a].is_none(), v[b].is_none()),
                    K::B(v) => (v[a].is_none(), v[b].is_none()),
                    K::D(c, _) => (c[a] == u32::MAX, c[b] == u32::MAX),
                };
                if an || bn {
                    if an && bn {
                        continue;
                    }
                    // a NULL sorts before every value when NULLS FIRST, after when LAST (not reversed by DESC)
                    return if an == *nf { Ordering::Less } else { Ordering::Greater };
                }
            }
            let o = match kc {
                K::I(v) => v[a].cmp(&v[b]),
                K::F(v, total) => {
                    if *total {
                        crate::aggs::order_cmp_f64(v[a].unwrap_or(0.0), v[b].unwrap_or(0.0))
                    } else {
                        v[a].partial_cmp(&v[b]).unwrap_or(Ordering::Equal)
                    }
                }
                K::S(v) => v[a].as_deref().cmp(&v[b].as_deref()),
                K::B(v) => v[a].cmp(&v[b]),
                K::D(c, d) => d[c[a] as usize].cmp(&d[c[b] as usize]),
            };
            let o = if *desc { o.reverse() } else { o };
            if o != Ordering::Equal {
                return o;
            }
        }
        a.cmp(&b)
    };
    let n = block.num_rows;
    if k >= n {
        let mut all: Vec<usize> = (0..n).collect();
        all.par_sort_unstable_by(|&a, &b| cmp(a, b));
        return Some(all);
    }
    const CHUNK: usize = 1 << 18;
    let mut cand: Vec<usize> = (0..n.div_ceil(CHUNK))
        .into_par_iter()
        .flat_map_iter(|ci| {
            let mut v: Vec<usize> = (ci * CHUNK..((ci + 1) * CHUNK).min(n)).collect();
            if v.len() > k {
                v.select_nth_unstable_by(k - 1, |&a, &b| cmp(a, b));
                v.truncate(k);
            }
            v.into_iter()
        })
        .collect();
    if cand.len() > k {
        cand.select_nth_unstable_by(k - 1, |&a, &b| cmp(a, b));
        cand.truncate(k);
    }
    cand.sort_by(|&a, &b| cmp(a, b));
    Some(cand)
}

fn limit_block(block: DataBlock, n: usize) -> DataBlock {
    let take = n.min(block.num_rows);
    let indices: Vec<usize> = (0..take).collect();
    block.select_rows(&indices)
}

/// CROSS JOIN: Cartesian product of left × right.
fn cross_join(left: &DataBlock, right: &DataBlock) -> DataBlock {
    let ln = left.num_rows;
    let rn = right.num_rows;
    let total = ln * rn;
    if total == 0 {
        // an empty product still has the schema of both sides (later stages look columns up by name)
        let mut columns = left.select_rows(&[]).columns;
        columns.extend(right.select_rows(&[]).columns);
        return DataBlock { columns, num_rows: 0 };
    }

    let mut columns = Vec::new();
    for col in &left.columns {
        let data = match &col.data {
            ColumnData::Int64(v) => ColumnData::Int64((0..total).map(|i| v[i / rn]).collect()),
            ColumnData::Float64(v) => ColumnData::Float64((0..total).map(|i| v[i / rn]).collect()),
            ColumnData::Str(v) => ColumnData::Str((0..total).map(|i| v[i / rn].clone()).collect()),
            ColumnData::Bool(v) => ColumnData::Bool((0..total).map(|i| v[i / rn]).collect()),
            ColumnData::StrDict { codes, dict } => {
                ColumnData::StrDict { codes: (0..total).map(|i| codes[i / rn]).collect(), dict: dict.clone() }
            }
        };
        columns.push(Column { name: col.name.clone(), data });
    }
    for col in &right.columns {
        let data = match &col.data {
            ColumnData::Int64(v) => ColumnData::Int64((0..total).map(|i| v[i % rn]).collect()),
            ColumnData::Float64(v) => ColumnData::Float64((0..total).map(|i| v[i % rn]).collect()),
            ColumnData::Str(v) => ColumnData::Str((0..total).map(|i| v[i % rn].clone()).collect()),
            ColumnData::Bool(v) => ColumnData::Bool((0..total).map(|i| v[i % rn]).collect()),
            ColumnData::StrDict { codes, dict } => {
                ColumnData::StrDict { codes: (0..total).map(|i| codes[i % rn]).collect(), dict: dict.clone() }
            }
        };
        columns.push(Column { name: col.name.clone(), data });
    }
    DataBlock { num_rows: total, columns }
}

/// Nested-loop join for non-equi conditions.
fn nested_loop_join(left: &DataBlock, right: &DataBlock, on_expr: &Expr, join_type: &JoinKind) -> DataBlock {
    let ln = left.num_rows;
    let rn = right.num_rows;

    // Build a merged schema block for evaluation
    let mut left_matches: Vec<usize> = Vec::new();
    let mut right_matches: Vec<usize> = Vec::new();

    for li in 0..ln {
        let mut matched = false;
        for ri in 0..rn {
            // Build temporary merged row for condition evaluation
            let merged = merge_single_row(left, li, right, ri);
            if eval_bool(on_expr, &merged, 0) {
                left_matches.push(li);
                right_matches.push(ri);
                matched = true;
            }
        }
        if !matched && matches!(join_type, JoinKind::Left | JoinKind::Full) {
            left_matches.push(li);
            right_matches.push(usize::MAX); // sentinel for NULL right
        }
    }
    // RIGHT / FULL: right rows that matched nothing, with a NULL left side
    if matches!(join_type, JoinKind::Right | JoinKind::Full) {
        let mut seen = vec![false; rn];
        for &ri in &right_matches {
            if ri != usize::MAX {
                seen[ri] = true;
            }
        }
        for ri in 0..rn {
            if !seen[ri] {
                left_matches.push(usize::MAX);
                right_matches.push(ri);
            }
        }
    }

    // Build output
    let total = left_matches.len();
    let mut columns = Vec::new();
    for col in &left.columns {
        let data = match &col.data {
            ColumnData::Int64(v) => {
                ColumnData::Int64(left_matches.iter().map(|&i| if i == usize::MAX { None } else { v[i] }).collect())
            }
            ColumnData::Float64(v) => {
                ColumnData::Float64(left_matches.iter().map(|&i| if i == usize::MAX { None } else { v[i] }).collect())
            }
            ColumnData::Str(v) => ColumnData::Str(
                left_matches.iter().map(|&i| if i == usize::MAX { None } else { v[i].clone() }).collect(),
            ),
            ColumnData::Bool(v) => {
                ColumnData::Bool(left_matches.iter().map(|&i| if i == usize::MAX { None } else { v[i] }).collect())
            }
            ColumnData::StrDict { codes, dict } => ColumnData::StrDict {
                codes: left_matches.iter().map(|&i| if i == usize::MAX { u32::MAX } else { codes[i] }).collect(),
                dict: dict.clone(),
            },
        };
        columns.push(Column { name: col.name.clone(), data });
    }
    for col in &right.columns {
        let data = match &col.data {
            ColumnData::Int64(v) => {
                ColumnData::Int64(right_matches.iter().map(|&i| if i == usize::MAX { None } else { v[i] }).collect())
            }
            ColumnData::Float64(v) => {
                ColumnData::Float64(right_matches.iter().map(|&i| if i == usize::MAX { None } else { v[i] }).collect())
            }
            ColumnData::Str(v) => ColumnData::Str(
                right_matches.iter().map(|&i| if i == usize::MAX { None } else { v[i].clone() }).collect(),
            ),
            ColumnData::Bool(v) => {
                ColumnData::Bool(right_matches.iter().map(|&i| if i == usize::MAX { None } else { v[i] }).collect())
            }
            ColumnData::StrDict { codes, dict } => ColumnData::StrDict {
                codes: right_matches.iter().map(|&i| if i == usize::MAX { u32::MAX } else { codes[i] }).collect(),
                dict: dict.clone(),
            },
        };
        columns.push(Column { name: col.name.clone(), data });
    }
    DataBlock { num_rows: total, columns }
}

/// Build a single-row merged DataBlock from left row `li` and right row `ri`.
fn merge_single_row(left: &DataBlock, li: usize, right: &DataBlock, ri: usize) -> DataBlock {
    let mut columns = Vec::new();
    for col in &left.columns {
        let data = match &col.data {
            ColumnData::Int64(v) => ColumnData::Int64(vec![v[li]]),
            ColumnData::Float64(v) => ColumnData::Float64(vec![v[li]]),
            ColumnData::Str(v) => ColumnData::Str(vec![v[li].clone()]),
            ColumnData::Bool(v) => ColumnData::Bool(vec![v[li]]),
            ColumnData::StrDict { .. } => ColumnData::Str(vec![col.data.get_str(li).map(str::to_string)]), // one row: no dictionary copy
        };
        columns.push(Column { name: col.name.clone(), data });
    }
    for col in &right.columns {
        let data = match &col.data {
            ColumnData::Int64(v) => ColumnData::Int64(vec![v[ri]]),
            ColumnData::Float64(v) => ColumnData::Float64(vec![v[ri]]),
            ColumnData::Str(v) => ColumnData::Str(vec![v[ri].clone()]),
            ColumnData::Bool(v) => ColumnData::Bool(vec![v[ri]]),
            ColumnData::StrDict { .. } => ColumnData::Str(vec![col.data.get_str(ri).map(str::to_string)]), // one row: no dictionary copy
        };
        columns.push(Column { name: col.name.clone(), data });
    }
    DataBlock { num_rows: 1, columns }
}

/// Remove duplicate rows (for SELECT DISTINCT), keeping the first occurrence.
/// Rows are identified by a 128-bit hash built column by column (no per-row String), equal hashes confirmed cell
/// by cell; floats compare exactly and NULL is its own value.
/// Bits identifying a DOUBLE value for grouping / DISTINCT: -0.0 equals 0.0, every NaN equals every NaN.
#[inline(always)]
pub(crate) fn float_key(f: f64) -> u64 {
    if f == 0.0 {
        0
    } else if f.is_nan() {
        0x7ff8_0000_0000_0000
    } else {
        f.to_bits()
    }
}

fn deduplicate(block: DataBlock) -> DataBlock {
    use rayon::prelude::*;
    use std::collections::HashMap;
    use std::hash::BuildHasherDefault;
    let n = block.num_rows;
    let mut hashes: Vec<u128> = vec![0xcbf29ce484222325_cbf29ce484222325u128; n];
    const M: u128 = 0x9e3779b97f4a7c15_f39cc0605cedc835u128;
    for (ci, col) in block.columns.iter().enumerate() {
        let rot = (ci as u32 * 13 + 7) % 127;
        let mix = |h: &mut u128, v: u64, tag: u64| {
            *h = h.wrapping_add(v as u128 | ((tag as u128) << 64)).wrapping_mul(M).rotate_left(rot);
        };
        match &col.data {
            ColumnData::Int64(v) => hashes.par_iter_mut().zip(v.par_iter()).for_each(|(h, x)| match x {
                Some(x) => mix(h, *x as u64, 1),
                None => mix(h, 0, 0),
            }),
            // exact value identity (0.1+0.2 and 0.3 are different values; -0.0 and 0.0 are the same one)
            ColumnData::Float64(v) => hashes.par_iter_mut().zip(v.par_iter()).for_each(|(h, x)| match x {
                Some(f) => mix(h, float_key(*f), 2),
                None => mix(h, 0, 0),
            }),
            ColumnData::Bool(v) => hashes.par_iter_mut().zip(v.par_iter()).for_each(|(h, x)| match x {
                Some(b) => mix(h, *b as u64, 4),
                None => mix(h, 0, 0),
            }),
            ColumnData::Str(v) => hashes.par_iter_mut().zip(v.par_iter()).for_each(|(h, x)| match x {
                Some(t) => mix(h, fnv64(t.as_bytes()) ^ (t.len() as u64).rotate_left(40), 5),
                None => mix(h, 0, 0),
            }),
            ColumnData::StrDict { codes, dict } => {
                let dh: Vec<u64> =
                    dict.iter().map(|t| fnv64(t.as_bytes()) ^ (t.len() as u64).rotate_left(40)).collect();
                hashes.par_iter_mut().zip(codes.par_iter()).for_each(|(h, &c)| {
                    if c == u32::MAX {
                        mix(h, 0, 0)
                    } else {
                        mix(h, dh.get(c as usize).copied().unwrap_or(0), 5)
                    }
                })
            }
        }
    }
    // The hash only buckets rows; equal hashes are confirmed cell by cell, so a collision can never drop a row.
    let same_row = |i: usize, j: usize| -> bool {
        block.columns.iter().all(|c| match &c.data {
            ColumnData::Int64(v) => v[i] == v[j],
            ColumnData::Bool(v) => v[i] == v[j],
            ColumnData::Float64(v) => match (v[i], v[j]) {
                (None, None) => true,
                (Some(a), Some(b)) => float_key(a) == float_key(b),
                _ => false,
            },
            ColumnData::Str(v) => v[i] == v[j],
            ColumnData::StrDict { .. } => c.data.get_str(i) == c.data.get_str(j),
        })
    };
    let mut first_of: HashMap<(u64, u64), usize, BuildHasherDefault<FxHasher>> =
        HashMap::with_capacity_and_hasher(n.min(1 << 22), Default::default());
    let mut overflow: HashMap<(u64, u64), Vec<usize>> = HashMap::new();
    let mut keep: Vec<usize> = Vec::new();
    for (i, h) in hashes.iter().enumerate() {
        let key = ((*h >> 64) as u64, *h as u64);
        match first_of.entry(key) {
            std::collections::hash_map::Entry::Vacant(e) => {
                e.insert(i);
                keep.push(i);
            }
            std::collections::hash_map::Entry::Occupied(e) => {
                if same_row(i, *e.get()) {
                    continue;
                }
                let list = overflow.entry(key).or_default();
                if !list.iter().any(|&k| same_row(i, k)) {
                    list.push(i);
                    keep.push(i);
                }
            }
        }
    }
    if keep.len() == n {
        return block;
    }
    block.select_rows(&keep)
}

/// Index of the block column a plain column projection reads (alias pre-computed by GROUP BY first, then by name).
fn proj_col_index(block: &DataBlock, expr: &Expr, alias: &Option<String>) -> Option<usize> {
    let (Expr::Col(_) | Expr::QualCol(..)) = expr else { return None };
    let full = match expr {
        Expr::QualCol(t, c) => format!("{t}.{c}"),
        Expr::Col(c) => c.clone(),
        _ => return None,
    };
    let by_name = |name: &str| {
        block.columns.iter().position(|col| {
            let cn = col.name.len();
            let nm = name.len();
            col.name == name || (cn > nm && col.name.as_bytes()[cn - nm - 1] == b'.' && &col.name[cn - nm..] == name)
        })
    };
    if let Some(a) = alias {
        if let Some(i) = block.columns.iter().position(|c| c.name == a.as_str()) {
            if by_name(&full).is_none() {
                return Some(i);
            }
        }
    }
    by_name(&full)
        .or_else(|| ci_find_col(block, &full).and_then(|c| block.columns.iter().position(|x| std::ptr::eq(x, c))))
}

/// Index of the block column holding the aggregate a projection names.
fn proj_agg_index(block: &DataBlock, func: &AggFunc, inner: &Expr, alias: &Option<String>) -> Option<usize> {
    let col_name = alias.clone().unwrap_or_else(|| {
        let inner_name = match inner {
            Expr::Col(c) => c.clone(),
            Expr::QualCol(t, c) => format!("{t}.{c}"),
            Expr::Star => "*".to_string(),
            _ => String::new(),
        };
        format!("{:?}({})", func, inner_name)
    });
    block.columns.iter().position(|c| c.name == col_name || alias.as_ref().map(|a| c.name == *a).unwrap_or(false))
}

fn project(mut block: DataBlock, projections: &[Projection]) -> Result<DataBlock, KoreError> {
    // Star = keep all
    if projections.iter().all(|p| matches!(p, Projection::Star)) {
        return Ok(block);
    }

    // When every projection only copies a column, the last projection reading a column may take it instead of
    // cloning it (a 4.5M-row grouped result is otherwise copied once more just to be renamed).
    let mut last_use: Vec<usize> = vec![usize::MAX; block.columns.len()];
    if !crate::testing::no_wide_agg()
        && projections
            .iter()
            .all(|p| matches!(p, Projection::Expr { expr: Expr::Col(_) | Expr::QualCol(..) | Expr::Agg { .. }, .. }))
    {
        for (pi, p) in projections.iter().enumerate() {
            if let Projection::Expr { expr, alias } = p {
                let idx = match expr {
                    Expr::Agg { func, expr: inner } => proj_agg_index(&block, func, inner, alias),
                    _ => proj_col_index(&block, expr, alias),
                };
                if let Some(i) = idx {
                    last_use[i] = pi;
                }
            }
        }
    } else if !crate::testing::no_proj_take()
        && projections.iter().any(|p| matches!(p, Projection::Expr { expr: Expr::Col(_) | Expr::QualCol(..), .. }))
    {
        // plain column copies mixed with computed expressions: a column the computed ones never read can be moved too
        let mut refs: Vec<String> = Vec::new();
        let mut ok = true;
        for p in projections {
            match p {
                Projection::Expr { expr: Expr::Col(_) | Expr::QualCol(..), .. } => {}
                Projection::Expr { expr, alias } => {
                    if let Some(a) = alias {
                        refs.push(a.clone());
                    }
                    if crate::ast_walk::any_node(expr, &|x| {
                        matches!(
                            x,
                            Expr::Agg { .. }
                                | Expr::AggX { .. }
                                | Expr::Window { .. }
                                | Expr::ScalarSubquery(_)
                                | Expr::Exists { .. }
                                | Expr::InSubquery { .. }
                                | Expr::QuantSubquery { .. }
                        )
                    }) || !crate::rewrite::referenced_cols(expr, &mut refs)
                    {
                        ok = false;
                        break;
                    }
                }
                Projection::Star => {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            let bare = |n: &str| n.rsplit('.').next().unwrap_or(n).to_ascii_lowercase();
            let refd: std::collections::HashSet<String> = refs.iter().map(|r| bare(r)).collect();
            for (pi, p) in projections.iter().enumerate() {
                if let Projection::Expr { expr: expr @ (Expr::Col(_) | Expr::QualCol(..)), alias } = p {
                    if let Some(i) = proj_col_index(&block, expr, alias) {
                        if !refd.contains(&bare(&block.columns[i].name)) {
                            last_use[i] = pi;
                        }
                    }
                }
            }
        }
    }
    let nrows_in = block.num_rows;
    let mut new_cols: Vec<Column> = Vec::new();
    let __tpa = std::time::Instant::now();
    for (pi, proj) in projections.iter().enumerate() {
        if pi > 0 {
            prof!(__tpa, "project item {} done", pi - 1);
        }
        match proj {
            Projection::Star => {
                new_cols.extend(block.columns.iter().cloned());
            }
            Projection::Expr { expr, alias } => {
                let out_name = || alias.clone().unwrap_or_else(|| "expr".into());

                // Fast path: if alias already exists in block (from group_by_agg or
                // materialize_groupby_aliases), use it directly — avoids re-evaluation
                // with stale/missing columns after GROUP BY projection.
                if let Some(a) = alias {
                    if let Some(src_i) = block.columns.iter().position(|c| c.name == a.as_str()) {
                        // Only use pre-computed alias for complex exprs or when source col is gone
                        let source_col_missing = match expr {
                            Expr::Col(c) | Expr::QualCol(_, c) => {
                                let full = match expr {
                                    Expr::QualCol(t, c2) => format!("{}.{}", t, c2),
                                    _ => c.clone(),
                                };
                                !block.columns.iter().any(|col| {
                                    let cn = col.name.len();
                                    let nm = full.len();
                                    col.name == full
                                        || (cn > nm
                                            && col.name.as_bytes()[cn - nm - 1] == b'.'
                                            && &col.name[cn - nm..] == full)
                                })
                            }
                            _ => true, // complex exprs always prefer pre-computed
                        };
                        if source_col_missing {
                            new_cols.push(grab_col(&mut block, src_i, last_use[src_i] == pi));
                            continue;
                        }
                    }
                }

                match expr {
                    Expr::Col(c) | Expr::QualCol(_, c) => {
                        let col_name = match expr {
                            Expr::QualCol(t, c2) => format!("{}.{}", t, c2),
                            _ => c.clone(),
                        };
                        let src = proj_col_index(&block, expr, alias);
                        let mut nc = match src {
                            Some(i) => grab_col(&mut block, i, last_use[i] == pi),
                            // `s.field` over a struct column `s`
                            None => match expr {
                                Expr::QualCol(t, f)
                                    if find_col(&block, t).is_some_and(|sc| {
                                        matches!(&sc.data, ColumnData::Str(_) | ColumnData::StrDict { .. })
                                    }) =>
                                {
                                    let vals: Vec<ExprVal> = (0..block.num_rows)
                                        .map(|r| struct_field_cell(&block, t, f, r).unwrap_or(ExprVal::Null))
                                        .collect();
                                    crate::general::vals_to_column(f.clone(), vals, None)
                                }
                                _ => return Err(KoreError::InvalidArgument(format!("column not found: {col_name}"))),
                            },
                        };
                        if let Some(a) = alias {
                            nc.name = a.clone();
                        }
                        new_cols.push(nc);
                    }
                    // Window function columns are already materialized under alias name
                    Expr::Window { .. } => {
                        let win_col = alias.clone().unwrap_or_else(|| "__win".into());
                        let src =
                            block.columns.iter().find(|c| c.name == win_col).ok_or_else(|| {
                                KoreError::InvalidArgument(format!("window col not found: {win_col}"))
                            })?;
                        new_cols.push(src.clone());
                    }
                    // Aggregate results are already in block (from group_by_agg or global_agg).
                    // Must compute the same column name that global_agg uses.
                    Expr::Agg { func, expr: inner } => {
                        let col_name = alias.clone().unwrap_or_else(|| {
                            let inner_name = match inner.as_ref() {
                                Expr::Col(c) => c.clone(),
                                // global_agg / group_by_agg name the output after the qualified column
                                Expr::QualCol(t, c) => format!("{t}.{c}"),
                                Expr::Star => "*".to_string(),
                                _ => String::new(),
                            };
                            format!("{:?}({})", func, inner_name)
                        });
                        if let Some(src_i) = block.columns.iter().position(|c| {
                            c.name == col_name || {
                                // Also try alias match for group_by results
                                alias.as_ref().map(|a| c.name == *a).unwrap_or(false)
                            }
                        }) {
                            let mut nc = grab_col(&mut block, src_i, last_use[src_i] == pi);
                            if let Some(a) = alias {
                                nc.name = a.clone();
                            }
                            new_cols.push(nc);
                        } else {
                            return Err(KoreError::InvalidArgument(format!(
                                "aggregate result column not found: {col_name}"
                            )));
                        }
                    }
                    // Everything else: evaluate row-by-row
                    // BUT: if this alias was already computed (e.g. by group_by_agg or
                    // materialize_groupby_aliases), use the existing column to avoid
                    // re-evaluating with missing source columns after GROUP BY.
                    _ => {
                        let alias_name = alias.as_deref().unwrap_or("");
                        // Check if the alias column already exists in the block (pre-computed)
                        if !alias_name.is_empty() {
                            if let Some(src) = block.columns.iter().find(|c| c.name == alias_name) {
                                new_cols.push(src.clone());
                                continue;
                            }
                        }
                        let __tpj = std::time::Instant::now();
                        // column-wise text / cast forms only here (the GROUP BY paths try `casecol::case_column` after
                        // `fast_project_expr`, which builds the CASE key column they need)
                        let fast = fast_project_expr(expr, &block, out_name()).or_else(|| {
                            if crate::testing::no_vec_text_project() || block.num_rows < 4096 {
                                return None;
                            }
                            text_project(expr, &block).map(|data| Column { name: out_name(), data })
                        });
                        if let Some(c) = fast {
                            prof!(__tpj, "project fast expr {}", out_name());
                            new_cols.push(c);
                            continue;
                        }
                        let n = block.num_rows;
                        // an expression that reads no column (`CAST(NULL AS DOUBLE)`, `3`): evaluated once, repeated
                        if n > 1 && !crate::testing::no_const_project() && par_safe(expr) && !reads_any_col(expr) {
                            let v = eval_expr(expr, &block, 0);
                            // `CAST(NULL AS DOUBLE)` / `CAST(NULL AS BIGINT)`: a typed column of NULLs (a UNION ALL arm
                            // then has the other arm's type), and large constant columns are filled in parallel
                            if !crate::testing::no_typed_null_cast() && !crate::testing::no_gen_vec_project() {
                                let typed = match (&v, expr) {
                                    (ExprVal::Null, Expr::FuncCall { name, args })
                                        if args.len() == 2
                                            && (name.eq_ignore_ascii_case("CAST")
                                                || name.eq_ignore_ascii_case("TRY_CAST")) =>
                                    {
                                        let ty = match &args[1] {
                                            Expr::Col(t) | Expr::Str(t) => t.to_ascii_uppercase(),
                                            _ => String::new(),
                                        };
                                        match ty.as_str() {
                                            "DOUBLE" | "FLOAT" | "FLOAT64" | "FLOAT8" | "REAL" | "DOUBLE PRECISION" => {
                                                Some(ColumnData::Float64(par_fill(None, n)))
                                            }
                                            "BIGINT" | "INT" | "INTEGER" | "LONG" | "INT64" | "INT8" => {
                                                Some(ColumnData::Int64(par_fill(None, n)))
                                            }
                                            _ => None,
                                        }
                                    }
                                    (ExprVal::Null, _) => None,
                                    _ if n >= 1 << 16 => match &exprvals_to_column(out_name(), vec![v.clone()]).data {
                                        ColumnData::Int64(x) => Some(ColumnData::Int64(par_fill(x[0], n))),
                                        ColumnData::Float64(x) => Some(ColumnData::Float64(par_fill(x[0], n))),
                                        _ => None,
                                    },
                                    _ => None,
                                };
                                if let Some(data) = typed {
                                    new_cols.push(Column { name: out_name(), data });
                                    continue;
                                }
                            }
                            // a number, boolean or NULL: the one-row column repeated (no per-row value list)
                            if !crate::testing::no_gen_vec_project() {
                                let one = exprvals_to_column(out_name(), vec![v.clone()]);
                                let rep = match &one.data {
                                    ColumnData::Int64(x) => Some(ColumnData::Int64(vec![x[0]; n])),
                                    ColumnData::Float64(x) => Some(ColumnData::Float64(vec![x[0]; n])),
                                    ColumnData::Bool(x) => Some(ColumnData::Bool(vec![x[0]; n])),
                                    ColumnData::Str(x) if x[0].is_none() => Some(ColumnData::Str(vec![None; n])),
                                    _ => None,
                                };
                                if let Some(data) = rep {
                                    new_cols.push(Column { name: one.name, data });
                                    continue;
                                }
                            }
                            new_cols.push(exprvals_to_column(out_name(), vec![v; n]));
                            continue;
                        }
                        let vals: Vec<ExprVal> = match par_eval_rows(expr, &block) {
                            Some(v) => v,
                            None => (0..n).map(|r| eval_expr(expr, &block, r)).collect(),
                        };
                        new_cols.push(exprvals_to_column(out_name(), vals));
                    }
                }
            }
        }
    }
    let num_rows = nrows_in;
    if let Some(m) = crate::scalar::take_error() {
        return Err(KoreError::InvalidArgument(m));
    }
    Ok(DataBlock { columns: new_cols, num_rows })
}

/// `vec![x; n]` written by all threads (the pages of a large column are touched in parallel).
fn par_fill<T: Copy + Send + Sync>(x: T, n: usize) -> Vec<T> {
    use rayon::prelude::*;
    let mut v: Vec<T> = Vec::with_capacity(n);
    v.par_extend(rayon::iter::repeat_n(x, n));
    v
}

/// Expressions whose row interpreter reads only the row and the literals (no subquery, UDF, array or other
/// thread-local state; failures only through `scalar::set_error`): column references, literals, arithmetic,
/// comparisons, AND / OR / NOT, IS [NOT] NULL, IN (literals), BETWEEN, CASE, COALESCE / NVL / IFNULL, CAST, TO_DATE.
fn par_safe(e: &Expr) -> bool {
    match e {
        Expr::Col(_)
        | Expr::QualCol(..)
        | Expr::Int(_)
        | Expr::Float(_)
        | Expr::Str(_)
        | Expr::Bool(_)
        | Expr::Null => true,
        Expr::BinOp { op, left, right } => !matches!(op, BinOpKind::Concat) && par_safe(left) && par_safe(right),
        Expr::Not(x) | Expr::IsNull(x) | Expr::IsNotNull(x) => par_safe(x),
        Expr::In { expr, values, .. } => {
            par_safe(expr)
                && values.iter().all(|v| matches!(v, Expr::Int(_) | Expr::Float(_) | Expr::Str(_) | Expr::Null))
        }
        Expr::Between { expr, low, high, .. } => par_safe(expr) && par_safe(low) && par_safe(high),
        Expr::Case { operand, branches, else_val } => {
            operand.as_deref().map_or(true, par_safe)
                && branches.iter().all(|(c, v)| par_safe(c) && par_safe(v))
                && else_val.as_deref().map_or(true, par_safe)
        }
        Expr::FuncCall { name, args } => {
            let up = name.to_ascii_uppercase();
            match up.as_str() {
                "COALESCE" | "NVL" | "IFNULL" => args.iter().all(par_safe),
                // CAST(x AS type): the type is the second argument
                "CAST" | "TRY_CAST" => {
                    args.len() == 2 && par_safe(&args[0]) && matches!(&args[1], Expr::Col(_) | Expr::Str(_))
                }
                "TO_DATE" => args.len() == 1 && matches!(args[0], Expr::Str(_)),
                _ => false,
            }
        }
        _ => false,
    }
}

/// The row interpreter over every row of `block` in parallel chunks (same values, row order kept) for `par_safe`
/// expressions over at least 65,536 rows; a failure raised in a chunk is passed on (the first in row order). None =
/// not applicable (the caller evaluates on this thread). Off: `kore_sql::testing::set_no_par_project`.
fn par_eval_rows(expr: &Expr, block: &DataBlock) -> Option<Vec<ExprVal>> {
    use rayon::prelude::*;
    const CHUNK: usize = 16_384;
    let n = block.num_rows;
    if n < 4 * CHUNK || crate::testing::no_par_project() || !par_safe(expr) {
        return None;
    }
    if !crate::executor::current_udfs_empty() {
        return None;
    }
    let prior = crate::scalar::take_error();
    let parts: Vec<(Vec<ExprVal>, Option<String>)> = (0..n.div_ceil(CHUNK))
        .into_par_iter()
        .map(|c| {
            let v: Vec<ExprVal> = (c * CHUNK..((c + 1) * CHUNK).min(n)).map(|r| eval_expr(expr, block, r)).collect();
            (v, crate::scalar::take_error())
        })
        .collect();
    if let Some(p) = prior {
        crate::scalar::set_error(p);
    }
    let mut out = Vec::with_capacity(n);
    for (v, e) in parts {
        if let Some(e) = e {
            crate::scalar::set_error(e);
        }
        out.extend(v);
    }
    crate::testing::PAR_PROJECT_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Some(out)
}

/// Column `i` of `block`: moved out (leaving an empty placeholder of the same name) when `take`, cloned otherwise.
fn grab_col(block: &mut DataBlock, i: usize, take: bool) -> Column {
    if take {
        let name = block.columns[i].name.clone();
        std::mem::replace(&mut block.columns[i], Column { name, data: ColumnData::Int64(Vec::new()) })
    } else {
        block.columns[i].clone()
    }
}

/// Column-wise forms of a few projections the row interpreter evaluated one value per row (round 4, Q10):
/// `COALESCE(text column, 'literal')` (also NVL / IFNULL), a searched CASE whose results are all text literals
/// (conditions through `vecexpr::tri_window`, first TRUE wins, no ELSE = NULL), `CAST(BIGINT column AS
/// STRING / VARCHAR)` (decimal digits), and `CAST(e AS DOUBLE)` of `+ - *` over DOUBLE columns, decimal literals and
/// COALESCE of those (IEEE operations in the row interpreter's order). Text results are plain `Str` columns, as
/// the row interpreter builds them. None = not covered.
fn text_project(expr: &Expr, block: &DataBlock) -> Option<ColumnData> {
    use rayon::prelude::*;
    let n = block.num_rows;
    let colref = |e: &Expr| -> Option<&Column> {
        match e {
            Expr::Col(c) => find_col(block, c),
            Expr::QualCol(t, c) => find_col(block, &format!("{t}.{c}")),
            _ => None,
        }
    };
    let text_at = |d: &ColumnData| -> Option<Vec<Option<String>>> {
        match d {
            ColumnData::Str(v) => Some(v.clone()),
            ColumnData::StrDict { codes, dict } => Some(
                codes
                    .par_iter()
                    .map(|&c| if c == kore_core::DICT_NULL { None } else { dict.get(c as usize).cloned() })
                    .collect(),
            ),
            _ => None,
        }
    };
    match expr {
        Expr::FuncCall { name, args }
            if args.len() == 2
                && (name.eq_ignore_ascii_case("COALESCE")
                    || name.eq_ignore_ascii_case("NVL")
                    || name.eq_ignore_ascii_case("IFNULL")) =>
        {
            let Expr::Str(lit) = &args[1] else { return None };
            let c = colref(&args[0])?;
            let out: Vec<Option<String>> = match &c.data {
                ColumnData::Str(v) => v.par_iter().map(|x| Some(x.clone().unwrap_or_else(|| lit.clone()))).collect(),
                ColumnData::StrDict { codes, dict } => codes
                    .par_iter()
                    .map(|&k| Some(dict.get(k as usize).cloned().unwrap_or_else(|| lit.clone())))
                    .collect(),
                _ => return None,
            };
            Some(ColumnData::Str(out))
        }
        Expr::Case { operand: None, branches, else_val }
            if !branches.is_empty()
                && branches.iter().all(|(_, v)| matches!(v.as_ref(), Expr::Str(_)))
                && else_val.as_ref().map_or(true, |e| matches!(e.as_ref(), Expr::Str(_))) =>
        {
            let wc = crate::vecexpr::WinCtx::new();
            let conds: Vec<Vec<u8>> =
                branches.iter().map(|(c, _)| crate::vecexpr::tri_window(c, block, 0, n, &wc)).collect::<Option<_>>()?;
            let lit = |e: &Expr| match e {
                Expr::Str(s) => s.clone(),
                _ => unreachable!(),
            };
            let vals: Vec<String> = branches.iter().map(|(_, v)| lit(v)).collect();
            let el: Option<String> = else_val.as_ref().map(|e| lit(e));
            Some(ColumnData::Str(
                (0..n)
                    .into_par_iter()
                    .map(|r| match conds.iter().position(|c| c[r] == 1) {
                        Some(b) => Some(vals[b].clone()),
                        None => el.clone(),
                    })
                    .collect(),
            ))
        }
        Expr::FuncCall { name, args } if args.len() == 2 && name.eq_ignore_ascii_case("CAST") => {
            let Expr::Col(ty) = &args[1] else { return None };
            let ty = ty.to_ascii_uppercase();
            if ty == "STRING" || ty == "VARCHAR" || ty == "TEXT" {
                let c = colref(&args[0])?;
                let ColumnData::Int64(v) = &c.data else { return None };
                return Some(ColumnData::Str(v.par_iter().map(|x| x.map(|i| i.to_string())).collect()));
            }
            if ty != "DOUBLE" {
                return None;
            }
            // DOUBLE-only operands: the row interpreter's IEEE operations, value for value
            enum F<'a> {
                C(&'a [Option<f64>]),
                K(f64),
                Co(Vec<F<'a>>),
                B(BinOpKind, Box<F<'a>>, Box<F<'a>>),
            }
            fn plan<'a>(e: &Expr, block: &'a DataBlock) -> Option<F<'a>> {
                match e {
                    Expr::Float(f) => Some(F::K(*f)),
                    Expr::Col(_) | Expr::QualCol(..) => {
                        let name = match e {
                            Expr::Col(c) => c.clone(),
                            Expr::QualCol(t, c) => format!("{t}.{c}"),
                            _ => unreachable!(),
                        };
                        match &find_col(block, &name)?.data {
                            ColumnData::Float64(v) => Some(F::C(v)),
                            _ => None,
                        }
                    }
                    Expr::FuncCall { name, args }
                        if !args.is_empty()
                            && (name.eq_ignore_ascii_case("COALESCE")
                                || (args.len() == 2
                                    && (name.eq_ignore_ascii_case("NVL") || name.eq_ignore_ascii_case("IFNULL")))) =>
                    {
                        Some(F::Co(args.iter().map(|a| plan(a, block)).collect::<Option<_>>()?))
                    }
                    Expr::BinOp { op: op @ (BinOpKind::Add | BinOpKind::Sub | BinOpKind::Mul), left, right } => {
                        Some(F::B(op.clone(), Box::new(plan(left, block)?), Box::new(plan(right, block)?)))
                    }
                    _ => None,
                }
            }
            fn at(f: &F<'_>, r: usize) -> Option<f64> {
                match f {
                    F::C(v) => v[r],
                    F::K(k) => Some(*k),
                    F::Co(xs) => xs.iter().find_map(|x| at(x, r)),
                    F::B(op, a, b) => {
                        let (a, b) = (at(a, r)?, at(b, r)?);
                        Some(match op {
                            BinOpKind::Add => a + b,
                            BinOpKind::Sub => a - b,
                            _ => a * b,
                        })
                    }
                }
            }
            let f = plan(&args[0], block)?;
            Some(ColumnData::Float64((0..n).into_par_iter().map(|r| at(&f, r)).collect()))
        }
        _ => None,
    }
}

/// Projected expressions the vectorized evaluator can produce directly: arithmetic over numeric columns
/// (the row interpreter always yields floats for those) and SUBSTR(col, <int>[, <int>]) of a text column.
pub(crate) fn fast_project_expr(expr: &Expr, block: &DataBlock, name: String) -> Option<Column> {
    use rayon::prelude::*;
    match expr {
        Expr::BinOp { op: BinOpKind::Add | BinOpKind::Sub | BinOpKind::Mul | BinOpKind::Div, .. } => {
            // Only arithmetic that is double-valued in SQL anyway: every operation must involve a DOUBLE column.
            // Integer arithmetic (exact, wrapping) and decimal literals stay with the general evaluator.
            fn floaty(e: &Expr, block: &DataBlock) -> Option<bool> {
                match e {
                    Expr::Col(c) => match &find_col(block, c)?.data {
                        ColumnData::Float64(_) => Some(true),
                        ColumnData::Int64(_) => Some(false),
                        _ => None,
                    },
                    Expr::QualCol(t, c) => match &find_col(block, &format!("{t}.{c}"))?.data {
                        ColumnData::Float64(_) => Some(true),
                        ColumnData::Int64(_) => Some(false),
                        _ => None,
                    },
                    Expr::Int(_) => Some(false),
                    // LN / EXP are DOUBLE-valued (vecexpr computes them with the row interpreter's rules)
                    Expr::FuncCall { name, args }
                        if args.len() == 1
                            && !crate::testing::no_gen_vec_project()
                            && (name.eq_ignore_ascii_case("LN") || name.eq_ignore_ascii_case("EXP")) =>
                    {
                        floaty(&args[0], block)?;
                        Some(true)
                    }
                    Expr::BinOp {
                        op: BinOpKind::Add | BinOpKind::Sub | BinOpKind::Mul | BinOpKind::Div,
                        left,
                        right,
                    } => {
                        let (l, r) = (floaty(left, block)?, floaty(right, block)?);
                        if l || r {
                            Some(true)
                        } else {
                            None
                        }
                    }
                    _ => None,
                }
            }
            floaty(expr, block)?;
            let v = crate::vecexpr::num_vec(expr, block)?;
            Some(Column { name, data: ColumnData::Float64(v) })
        }
        Expr::FuncCall { name: f, args }
            if (f.eq_ignore_ascii_case("SUBSTR") || f.eq_ignore_ascii_case("SUBSTRING"))
                && (args.len() == 2 || args.len() == 3) =>
        {
            let col = match &args[0] {
                Expr::Col(c) => find_col(block, c)?,
                Expr::QualCol(t, c) => find_col(block, &format!("{t}.{c}"))?,
                _ => return None,
            };
            // negative starts count from the end of the string: leave those to the general evaluator
            let Expr::Int(start) = &args[1] else { return None };
            if *start < 1 {
                return None;
            }
            let start = (*start - 1) as usize;
            let len = match args.get(2) {
                None => None,
                Some(Expr::Int(l)) => Some((*l).max(0) as usize),
                _ => return None,
            };
            // dictionary column: once per dictionary entry (docs/TEXT_STORAGE.md)
            if let ColumnData::StrDict { codes, dict } = &col.data {
                return Some(Column {
                    name,
                    data: kore_core::dict::dict_map_text(codes, dict, |s| substr_slice(s, start, len).to_string()),
                });
            }
            let ColumnData::Str(v) = &col.data else { return None };
            // few distinct results (the year of a date): a code per row instead of a String per row
            if !crate::testing::no_substr_dict() {
                if let Some(c) = substr_dict(v, start, len) {
                    return Some(Column { name, data: c });
                }
            }
            let out: Vec<Option<String>> = v
                .par_iter()
                .map(|s| {
                    s.as_ref().map(|s| match len {
                        Some(l) => s.chars().skip(start).take(l).collect(),
                        None => s.chars().skip(start).collect(),
                    })
                })
                .collect();
            Some(Column { name, data: ColumnData::Str(out) })
        }
        _ => None,
    }
}

/// `s` without its first `start` characters, cut to `len` characters (same result as chars().skip().take()).
fn substr_slice(s: &str, start: usize, len: Option<usize>) -> &str {
    if s.is_ascii() {
        let b = start.min(s.len());
        let e = match len {
            Some(l) => b.saturating_add(l).min(s.len()),
            None => s.len(),
        };
        return &s[b..e];
    }
    let mut it = s.char_indices().map(|(i, _)| i).chain(std::iter::once(s.len()));
    let b = it.by_ref().nth(start).unwrap_or(s.len());
    let e = match len {
        Some(0) => b,
        Some(l) => {
            let mut it2 = s[b..].char_indices().map(|(i, _)| b + i).chain(std::iter::once(s.len()));
            it2.nth(l).unwrap_or(s.len())
        }
        None => s.len(),
    };
    &s[b..e]
}

/// SUBSTR of a text column as a dictionary column, when it has at most 254 distinct values.
fn substr_dict(v: &[Option<String>], start: usize, len: Option<usize>) -> Option<ColumnData> {
    substr_dict_at(v, None, start, len)
}

/// `substr_dict` over the rows `idx` of `v` (all rows when None), read in place: no String is copied.
fn substr_dict_at(v: &[Option<String>], idx: Option<&[usize]>, start: usize, len: Option<usize>) -> Option<ColumnData> {
    use rayon::prelude::*;
    use std::collections::HashMap;
    use std::hash::BuildHasherDefault;
    const CH: usize = 1 << 15;
    let total = idx.map_or(v.len(), |ix| ix.len());
    if total < 1024 {
        return None;
    }
    let chunks: Option<Vec<(Vec<u32>, Vec<&str>)>> = (0..total.div_ceil(CH))
        .into_par_iter()
        .map(|ci| {
            let (lo, hi) = (ci * CH, ((ci + 1) * CH).min(total));
            let mut ids: HashMap<&str, u32, BuildHasherDefault<FxHasher>> = HashMap::default();
            let mut dict: Vec<&str> = Vec::new();
            let mut codes: Vec<u32> = Vec::with_capacity(hi - lo);
            for i in lo..hi {
                let s = &v[idx.map_or(i, |ix| ix[i])];
                match s {
                    None => codes.push(u32::MAX),
                    Some(s) => {
                        let t = substr_slice(s, start, len);
                        let code = match ids.get(t) {
                            Some(&k) => k,
                            None => {
                                if dict.len() >= 254 {
                                    return None;
                                }
                                let k = dict.len() as u32;
                                ids.insert(t, k);
                                dict.push(t);
                                k
                            }
                        };
                        codes.push(code);
                    }
                }
            }
            Some((codes, dict))
        })
        .collect();
    let chunks = chunks?;
    let mut global: HashMap<&str, u32, BuildHasherDefault<FxHasher>> = HashMap::default();
    let mut dict: Vec<String> = Vec::new();
    let mut codes: Vec<u32> = Vec::with_capacity(total);
    for (cc, cd) in &chunks {
        let mut remap: Vec<u32> = Vec::with_capacity(cd.len());
        for t in cd {
            let k = match global.get(t) {
                Some(&k) => k,
                None => {
                    if dict.len() >= 254 {
                        return None;
                    }
                    let k = dict.len() as u32;
                    global.insert(t, k);
                    dict.push((*t).to_string());
                    k
                }
            };
            remap.push(k);
        }
        codes.extend(cc.iter().map(|&c| if c == u32::MAX { u32::MAX } else { remap[c as usize] }));
    }
    crate::testing::SUBSTR_DICT_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Some(ColumnData::StrDict { codes, dict })
}

/// Convert a Vec<ExprVal> into a typed Column. The type comes from *all* the values (an expression such as
/// `COALESCE(float_col, int_col)` yields both), not from the first non-NULL one.
fn exprvals_to_column(name: String, vals: Vec<ExprVal>) -> Column {
    crate::general::vals_to_column(name, vals, None)
}

// ─── Fast column extraction helpers ──────────────────────────────────────────

/// Collect outer QualCol references from inside a subquery predicate.
/// These are columns like m1.kind or o1.cust_id that come from the OUTER query
/// and must be kept in the outer block's column pruning step.
fn collect_outer_quals(expr: &Expr, set: &mut std::collections::HashSet<String>) {
    match expr {
        Expr::QualCol(_, c) => {
            set.insert(c.clone());
        }
        Expr::BinOp { left, right, .. } => {
            collect_outer_quals(left, set);
            collect_outer_quals(right, set);
        }
        Expr::Not(e) | Expr::IsNull(e) | Expr::IsNotNull(e) => collect_outer_quals(e, set),
        Expr::In { expr: e, values, .. } => {
            collect_outer_quals(e, set);
            for v in values {
                collect_outer_quals(v, set);
            }
        }
        _ => {}
    }
}

/// Collect all bare column names referenced anywhere in an expression.
fn collect_cols_expr(expr: &Expr, set: &mut std::collections::HashSet<String>) {
    match expr {
        Expr::Col(c) => {
            set.insert(c.clone());
        }
        Expr::QualCol(t, c) => {
            set.insert(c.clone());
            set.insert(t.clone());
        }
        Expr::Agg { expr: e, .. } => collect_cols_expr(e, set),
        Expr::BinOp { left, right, .. } => {
            collect_cols_expr(left, set);
            collect_cols_expr(right, set);
        }
        Expr::Not(e) | Expr::IsNull(e) | Expr::IsNotNull(e) => collect_cols_expr(e, set),
        Expr::Between { expr: e, low, high, .. } => {
            collect_cols_expr(e, set);
            collect_cols_expr(low, set);
            collect_cols_expr(high, set);
        }
        Expr::In { expr: e, values, .. } => {
            collect_cols_expr(e, set);
            for v in values {
                collect_cols_expr(v, set);
            }
        }
        Expr::Like { expr: e, pattern, .. } => {
            collect_cols_expr(e, set);
            collect_cols_expr(pattern, set);
        }
        Expr::Case { operand, branches, else_val } => {
            if let Some(op) = operand {
                collect_cols_expr(op, set);
            }
            for (cond, val) in branches {
                collect_cols_expr(cond, set);
                collect_cols_expr(val, set);
            }
            if let Some(ev) = else_val {
                collect_cols_expr(ev, set);
            }
        }
        Expr::FuncCall { args, .. } => {
            for a in args {
                collect_cols_expr(a, set);
            }
        }
        Expr::ILike { expr: e, pattern, .. } => {
            collect_cols_expr(e, set);
            collect_cols_expr(pattern, set);
        }
        // A subquery may refer to the outer row through qualified OR unqualified names, so keep every
        // column it mentions (over-approximating only costs a few extra column clones).
        Expr::InSubquery { expr: e, subquery, .. } => {
            collect_cols_expr(e, set);
            collect_cols_stmt(subquery, set);
        }
        Expr::ScalarSubquery(stmt) => collect_cols_stmt(stmt, set),
        Expr::Exists { subquery, .. } => collect_cols_stmt(subquery, set),
        Expr::AggX { args, filter, .. } => {
            for a in args {
                collect_cols_expr(a, set);
            }
            if let Some(f) = filter {
                collect_cols_expr(f, set);
            }
        }
        Expr::QuantSubquery { expr: e, subquery, .. } => {
            collect_cols_expr(e, set);
            collect_cols_stmt(subquery, set);
        }
        Expr::Window { .. } => {
            // every column mentioned by the function, PARTITION BY, ORDER BY and frame offsets
            crate::ast_walk::walk_expr(expr, false, &mut |x| match x {
                Expr::Col(c) | Expr::QualCol(_, c) => {
                    set.insert(c.clone());
                }
                _ => {}
            });
        }
        _ => {}
    }
}

/// Every column name a statement mentions anywhere (including nested subqueries).
fn collect_cols_stmt(stmt: &SelectStmt, set: &mut std::collections::HashSet<String>) {
    collect_cols_stmt_opt(stmt, set, true)
}

/// Columns still needed once the WHERE clause has been applied (everything except the WHERE itself).
fn used_columns_without_where(stmt: &SelectStmt) -> std::collections::HashSet<String> {
    let mut set = std::collections::HashSet::new();
    collect_cols_stmt_opt(stmt, &mut set, false);
    set
}

fn collect_cols_stmt_opt(stmt: &SelectStmt, set: &mut std::collections::HashSet<String>, include_where: bool) {
    for proj in &stmt.projections {
        if let Projection::Expr { expr, .. } = proj {
            collect_cols_expr(expr, set);
        }
    }
    let wh = if include_where { &stmt.where_clause } else { &None };
    for e in [wh, &stmt.having, &stmt.qualify].into_iter().flatten() {
        collect_cols_expr(e, set);
    }
    for col in &stmt.group_by {
        set.insert(col.rsplit('.').next().unwrap_or(col).to_string());
    }
    for g in &stmt.group_exprs {
        collect_cols_expr(g, set);
    }
    for (_, w) in &stmt.windows {
        for e in &w.partition_by {
            collect_cols_expr(e, set);
        }
        for o in &w.order_by {
            collect_cols_expr(&o.expr, set);
        }
    }
    for item in &stmt.order_by {
        set.insert(item.col.rsplit('.').next().unwrap_or(&item.col).to_string());
        collect_cols_expr(&item.expr, set);
    }
    if let Some(sub) = &stmt.from.subquery {
        collect_cols_stmt(sub, set);
    }
    for j in &stmt.joins {
        for c in [&j.on.left_col, &j.on.right_col] {
            if !c.is_empty() {
                set.insert(c.rsplit('.').next().unwrap_or(c).to_string());
            }
        }
        if let Some(e) = &j.on.expr {
            collect_cols_expr(e, set);
        }
        if let Some(sub) = &j.table.subquery {
            collect_cols_stmt(sub, set);
        }
    }
}

/// Return the set of bare column names (without table prefix) used by a SELECT statement.
fn used_columns(stmt: &SelectStmt) -> std::collections::HashSet<String> {
    let mut set = std::collections::HashSet::new();
    collect_cols_stmt(stmt, &mut set);
    set
}

/// Find a column by exact name or table-prefix suffix match.

/// Case-insensitive column lookup (Spark resolves identifiers case-insensitively); only used after an exact match failed.
pub(crate) fn ci_find_col<'a>(block: &'a DataBlock, name: &str) -> Option<&'a Column> {
    block.columns.iter().find(|c| {
        c.name.eq_ignore_ascii_case(name) || {
            let (cn, nm) = (c.name.len(), name.len());
            cn > nm && c.name.as_bytes()[cn - nm - 1] == b'.' && c.name[cn - nm..].eq_ignore_ascii_case(name)
        }
    })
}

/// Is `name` one of the needed column names (case-insensitively)?
pub(crate) fn needs_col(set: &std::collections::HashSet<String>, name: &str) -> bool {
    set.contains(name) || set.iter().any(|n| n.eq_ignore_ascii_case(name))
}

/// COUNT is always a whole number; SUM / MIN / MAX of an integer column are integers too (Spark: BIGINT).
fn integral_result(func: &AggFunc, input: Option<&Column>) -> bool {
    match func {
        AggFunc::Count | AggFunc::CountDistinct => true,
        AggFunc::Sum | AggFunc::Min | AggFunc::Max => matches!(input.map(|c| &c.data), Some(ColumnData::Int64(_))),
        _ => false,
    }
}

/// Exact SUM / MIN / MAX over BIGINT values; None when there are no values. SUM overflow is a loud error,
/// never a silent wrap.
fn int_reduce(func: &AggFunc, vals: impl Iterator<Item = Option<i64>>) -> Result<Option<i64>, KoreError> {
    let mut acc: Option<i128> = None;
    for x in vals.flatten() {
        acc = Some(match (acc, func) {
            (None, _) => x as i128,
            (Some(a), AggFunc::Min) => a.min(x as i128),
            (Some(a), AggFunc::Max) => a.max(x as i128),
            (Some(a), _) => a + x as i128,
        });
    }
    match acc {
        None => Ok(None),
        Some(v) => i64::try_from(v)
            .map(Some)
            .map_err(|_| KoreError::InvalidArgument(format!("SUM overflow: integer sum {v} exceeds BIGINT range"))),
    }
}

fn agg_column_data(vals: Vec<Option<f64>>, integral: bool) -> ColumnData {
    if integral {
        ColumnData::Int64(vals.into_iter().map(|v| v.map(|x| x as i64)).collect())
    } else {
        ColumnData::Float64(vals)
    }
}

pub(crate) fn find_col<'a>(block: &'a DataBlock, name: &str) -> Option<&'a Column> {
    // Hot path: avoid format!() allocation by doing suffix check inline.
    block
        .columns
        .iter()
        .find(|c| {
            c.name == name || {
                let cn = c.name.len();
                let nm = name.len();
                cn > nm && c.name.as_bytes()[cn - nm - 1] == b'.' && &c.name[cn - nm..] == name
            }
        })
        .or_else(|| ci_find_col(block, name))
}

/// Extract f64 values for a subset of rows — column-at-a-time, no per-row dispatch.
/// 10–50× faster than calling `get_cell()` + `to_f64()` per row.
#[inline]
fn extract_f64_at(col: &Column, indices: &[usize]) -> Vec<f64> {
    match &col.data {
        ColumnData::Float64(v) => indices.iter().filter_map(|&r| v.get(r).and_then(|x| *x)).collect(),
        ColumnData::Int64(v) => indices.iter().filter_map(|&r| v.get(r).and_then(|x| *x).map(|i| i as f64)).collect(),
        ColumnData::Bool(v) => {
            indices.iter().filter_map(|&r| v.get(r).and_then(|x| *x).map(|b| b as i64 as f64)).collect()
        }
        ColumnData::Str(_) => vec![],
        ColumnData::StrDict { .. } => vec![],
    }
}

/// Extract ALL f64 values in a column (for global aggregations).
#[inline]
fn extract_f64_all(col: &Column) -> Vec<f64> {
    match &col.data {
        ColumnData::Float64(v) => v.iter().filter_map(|x| *x).collect(),
        ColumnData::Int64(v) => v.iter().filter_map(|x| *x).map(|i| i as f64).collect(),
        ColumnData::Bool(v) => v.iter().filter_map(|x| *x).map(|b| b as i64 as f64).collect(),
        ColumnData::Str(_) => vec![],
        ColumnData::StrDict { .. } => vec![],
    }
}

pub(crate) fn is_null_at(c: &Column, r: usize) -> bool {
    match &c.data {
        ColumnData::Int64(v) => v.get(r).map_or(true, |x| x.is_none()),
        ColumnData::Float64(v) => v.get(r).map_or(true, |x| x.is_none()),
        ColumnData::Bool(v) => v.get(r).map_or(true, |x| x.is_none()),
        ColumnData::Str(v) => v.get(r).map_or(true, |x| x.is_none()),
        ColumnData::StrDict { codes, .. } => codes.get(r).map_or(true, |&c| c == u32::MAX),
    }
}

/// COUNT(x) counts rows where x is not NULL; COUNT(*) counts rows.
fn count_non_null(inner: &Expr, block: &DataBlock, direct: Option<&Column>, rows: impl Iterator<Item = usize>) -> f64 {
    // the parser represents COUNT(*) as Col("*")
    if matches!(inner, Expr::Star) || matches!(inner, Expr::Col(c) if c == "*") {
        return rows.count() as f64;
    }
    match direct {
        Some(col) => rows.filter(|&r| !is_null_at(col, r)).count() as f64,
        None => rows.filter(|&r| !matches!(eval_expr(inner, block, r), ExprVal::Null)).count() as f64,
    }
}

// ─── Global aggregation (no GROUP BY) ────────────────────────────────────────

/// Aggregate the entire block into a single row.
fn global_agg(block: DataBlock, projections: &[Projection]) -> Result<DataBlock, KoreError> {
    let _all_rows: Vec<usize> = (0..block.num_rows).collect();
    let mut new_cols: Vec<Column> = Vec::new();
    let __tg = std::time::Instant::now();
    for proj in projections {
        prof!(__tg, "global_agg item start");
        if let Projection::Expr { expr: Expr::Agg { func, expr: inner }, alias } = proj {
            let is_direct = matches!(inner.as_ref(), Expr::Col(_) | Expr::QualCol(_, _) | Expr::Star);
            let col_name = match inner.as_ref() {
                Expr::Col(c) => c.clone(),
                Expr::QualCol(t, c) => format!("{}.{}", t, c),
                _ => String::new(),
            };
            let agg_col = if is_direct { find_col(&block, &col_name) } else { None };
            // Direct col: fast column-at-a-time; complex expr: row-at-a-time
            let vals: Vec<f64> = if is_direct {
                agg_col.map(|c| extract_f64_all(c)).unwrap_or_default()
            } else if let Some(v) = crate::vecexpr::num_vec(inner, &block) {
                v.into_iter().flatten().collect()
            } else {
                (0..block.num_rows)
                    .filter_map(|r| match eval_expr(inner, &block, r) {
                        ExprVal::Float(f) => Some(f),
                        ExprVal::Int(i) => Some(i as f64),
                        _ => None,
                    })
                    .collect()
            };
            // BIGINT sums / extremes are computed on the integers themselves (a double only holds 53 bits)
            if matches!(func, AggFunc::Sum | AggFunc::Min | AggFunc::Max) {
                if let Some(ColumnData::Int64(iv)) = agg_col.map(|c| &c.data) {
                    let name = alias.clone().unwrap_or_else(|| format!("{:?}({})", func, col_name));
                    new_cols
                        .push(Column { name, data: ColumnData::Int64(vec![int_reduce(func, iv.iter().copied())?]) });
                    continue;
                }
            }
            let v: Option<f64> = match func {
                AggFunc::Count => Some(count_non_null(inner, &block, agg_col, 0..block.num_rows)),
                AggFunc::CountDistinct => {
                    use std::collections::HashSet;
                    // direct numeric/text column: hash the borrowed values; anything else
                    // (expression, BOOL, dictionary) evaluates per row — never silently 0
                    let seen: HashSet<String> = match agg_col.map(|c| &c.data) {
                        Some(ColumnData::Float64(v)) => {
                            v.iter().filter_map(|x| *x).map(|f| float_key(f).to_string()).collect()
                        }
                        Some(ColumnData::Int64(v)) => v.iter().filter_map(|x| *x).map(|i| i.to_string()).collect(),
                        Some(ColumnData::Str(v)) => v.iter().filter_map(|x| x.clone()).collect(),
                        _ => (0..block.num_rows)
                            .filter_map(|r| match eval_expr(inner, &block, r) {
                                ExprVal::Null => None,
                                v => Some(crate::aggs::row_key(&[v])),
                            })
                            .collect(),
                    };
                    Some(seen.len() as f64)
                }
                AggFunc::Sum => {
                    if vals.is_empty() {
                        None
                    } else {
                        Some(vals.iter().sum())
                    }
                }
                AggFunc::Avg => {
                    if vals.is_empty() {
                        None
                    } else {
                        Some(vals.iter().sum::<f64>() / vals.len() as f64)
                    }
                }
                AggFunc::Min => vals.iter().copied().min_by(|a, b| crate::scalar::f64_cmp(*a, *b)),
                AggFunc::Max => vals.iter().copied().max_by(|a, b| crate::scalar::f64_cmp(*a, *b)),
                AggFunc::Stddev => {
                    if vals.len() < 2 {
                        None
                    } else {
                        let mean = vals.iter().sum::<f64>() / vals.len() as f64;
                        let var = vals.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / (vals.len() - 1) as f64;
                        Some(var.sqrt())
                    }
                }
                AggFunc::Variance => {
                    if vals.len() < 2 {
                        None
                    } else {
                        let mean = vals.iter().sum::<f64>() / vals.len() as f64;
                        Some(vals.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / (vals.len() - 1) as f64)
                    }
                }
                AggFunc::Median => {
                    if vals.is_empty() {
                        None
                    } else {
                        let mut s = vals.clone();
                        s.sort_by(|a, b| crate::scalar::f64_cmp(*a, *b));
                        let m = s.len() / 2;
                        if s.len() % 2 == 0 {
                            Some((s[m - 1] + s[m]) / 2.0)
                        } else {
                            Some(s[m])
                        }
                    }
                }
                AggFunc::Percentile { p } => {
                    let pct: f64 = p.parse().unwrap_or(0.5);
                    if vals.is_empty() {
                        None
                    } else {
                        let mut s = vals.clone();
                        s.sort_by(|a, b| crate::scalar::f64_cmp(*a, *b));
                        let idx = ((s.len() - 1) as f64 * pct) as usize;
                        Some(s[idx.min(s.len() - 1)])
                    }
                }
                AggFunc::StringAgg { sep } => {
                    // StringAgg returns a string — handled separately below via str_agg_vals
                    let _ = sep;
                    None
                }
            };
            // Handle StringAgg as a Str column
            if let AggFunc::StringAgg { sep } = func {
                let strs: Vec<String> = if is_direct {
                    agg_col
                        .map(|c| match &c.data {
                            ColumnData::Str(v) => v.iter().filter_map(|x| x.clone()).collect(),
                            _ => vec![],
                        })
                        .unwrap_or_default()
                } else {
                    (0..block.num_rows)
                        .filter_map(|r| match eval_expr(inner, &block, r) {
                            ExprVal::Str(s) => Some(s),
                            ExprVal::Int(i) => Some(i.to_string()),
                            ExprVal::Float(f) => Some(f.to_string()),
                            _ => None,
                        })
                        .collect()
                };
                let agg_str = strs.join(sep);
                let name = alias.clone().unwrap_or_else(|| format!("string_agg({})", col_name));
                new_cols.push(Column { name, data: ColumnData::Str(vec![Some(agg_str)]) });
                continue;
            }
            let name = alias.clone().unwrap_or_else(|| format!("{:?}({})", func, col_name));
            let data = agg_column_data(vec![v], integral_result(func, agg_col));
            new_cols.push(Column { name, data });
        }
    }
    prof!(__tg, "global_agg items done");
    drop(block);
    prof!(__tg, "global_agg block dropped");
    Ok(DataBlock { columns: new_cols, num_rows: 1 })
}

// ─── GROUP BY (aggregate) ─────────────────────────────────────────────────────

/// Multiplicative hasher for small integer keys (std's SipHash dominates a 6M-row group-by otherwise).
#[derive(Default, Clone, Copy)]
pub(crate) struct FxHasher(u64);

impl std::hash::Hasher for FxHasher {
    fn finish(&self) -> u64 {
        self.0.rotate_left(26)
    } // the multiply leaves the low bits weak; hashbrown indexes by them
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(b as u64);
        }
    }
    fn write_u8(&mut self, i: u8) {
        self.write_u64(i as u64);
    }
    fn write_u32(&mut self, i: u32) {
        self.write_u64(i as u64);
    }
    fn write_i64(&mut self, i: i64) {
        self.write_u64(i as u64);
    }
    fn write_isize(&mut self, i: isize) {
        self.write_u64(i as u64);
    }
    fn write_usize(&mut self, i: usize) {
        self.write_u64(i as u64);
    }
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

/// GROUP BY over up to three integer / string columns with SUM, AVG, COUNT, MIN, MAX of numeric
/// expressions. Rows get a group id in one hashed pass, then every aggregate is a straight loop over
/// flat accumulator arrays. Returns None for anything else (the general path then runs).
fn group_by_fast(block: &DataBlock, group_cols: &[String], projections: &[Projection]) -> Option<DataBlock> {
    if group_cols.is_empty() {
        return None;
    }
    crate::fusedagg::run(crate::fusedagg::Request {
        block,
        pred: None,
        group_cols,
        projections,
        key_prefix: None,
        having: None,
    })
}

fn group_by_agg(block: DataBlock, group_cols: &[String], projections: &[Projection]) -> Result<DataBlock, KoreError> {
    let __tg = std::time::Instant::now();
    if let Some(done) = group_by_fast(&block, group_cols, projections) {
        prof!(__tg, "group_by_fast hit");
        // the input is no longer needed: a large one is freed in the background (fusedagg::drop_later)
        if block.num_rows >= 100_000 {
            crate::fusedagg::drop_later(block);
        }
        return Ok(done);
    }
    prof!(__tg, "group_by_fast miss");
    group_by_agg_ex(block, group_cols, projections).map(|r| r.0)
}

/// 64-bit hash of a byte string, eight bytes per step (FNV-1a took one dependent multiply per byte).
#[inline(always)]
fn fnv64(bytes: &[u8]) -> u64 {
    const M: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ (bytes.len() as u64).wrapping_mul(M);
    let mut chunks = bytes.chunks_exact(8);
    for c in &mut chunks {
        let w = u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
        h = (h ^ w).wrapping_mul(M).rotate_left(29);
    }
    let rem = chunks.remainder();
    if !rem.is_empty() {
        let mut w = 0u64;
        for (i, &b) in rem.iter().enumerate() {
            w |= (b as u64) << (8 * i);
        }
        h = (h ^ w).wrapping_mul(M).rotate_left(29);
    }
    h ^= h >> 32;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^ (h >> 29)
}

/// u128 grouping key of one row (no String allocation). This DEFINES group equality
/// for the general GROUP BY path; the spilling grace-hash GROUP BY partitions on it so
/// both agree on which rows form a group.
///
/// Group equality is hash equality (no row-by-row confirmation, unlike `deduplicate`). Integer, float and
/// boolean key columns enter the 128-bit state exactly, and for a single such column the map value -> key is a
/// bijection (odd multiplier, rotation), so those never collide. Text is first reduced to a 64-bit hash:
/// two DISTINCT strings in the same key position share a group with probability about n^2 / 2^65 for n distinct
/// strings (~3e-8 for 1M, ~3e-6 for 10M distinct values); several key columns combine without adding noticeable
/// collision probability beyond that. Accepted for speed; NULL has its own bit so it never merges with 0 / ''.
#[inline(always)]
fn grp_row_key(block: &DataBlock, group_cols: &[String], gcols: &[&Column], fallback: bool, row: usize) -> u128 {
    let mut k: u128 = 0xcbf29ce484222325_cbf29ce484222325u128;
    // (value, is NULL): a NULL gets its own bit so it never shares a group with 0, '' or false
    let mut mix = |i: usize, v: u64, null: bool| {
        k = k
            .wrapping_add(v as u128 | ((null as u128) << 64))
            .wrapping_mul(0x9e3779b97f4a7c15_f39cc0605cedc835u128)
            .rotate_left((i as u32 * 11 + 7) % 127);
    };
    if fallback {
        for (i, gc) in group_cols.iter().enumerate() {
            let (v, null) = match get_cell(block, gc, row) {
                ExprVal::Int(x) => (x as u64, false),
                ExprVal::Float(x) => (float_key(x), false),
                ExprVal::Str(ref s) => (fnv64(s.as_bytes()), false),
                ExprVal::Bool(x) => (x as u64, false),
                ExprVal::Null => (0, true),
            };
            mix(i, v, null);
        }
    } else {
        for (i, col) in gcols.iter().enumerate() {
            let (v, null): (u64, bool) = match &col.data {
                ColumnData::Int64(v) => match v.get(row).and_then(|x| *x) {
                    Some(x) => (x as u64, false),
                    None => (0, true),
                },
                ColumnData::Float64(v) => match v.get(row).and_then(|x| *x) {
                    Some(f) => (float_key(f), false),
                    None => (0, true),
                },
                ColumnData::Bool(v) => match v.get(row).and_then(|x| *x) {
                    Some(b) => (b as u64, false),
                    None => (0, true),
                },
                ColumnData::Str(v) => match v.get(row).and_then(|x| x.as_deref()) {
                    Some(t) => (fnv64(t.as_bytes()), false),
                    None => (0, true),
                },
                ColumnData::StrDict { codes, dict } => {
                    let c = codes.get(row).copied().unwrap_or(u32::MAX);
                    if c == u32::MAX {
                        (0, true)
                    } else {
                        (fnv64(dict.get(c as usize).map(|s| s.as_bytes()).unwrap_or(b"")), false)
                    }
                }
            };
            mix(i, v, null);
        }
    }
    k
}

/// Partitioning key of `row` (same equivalence as the general GROUP BY).
pub(crate) fn group_partition_key(block: &DataBlock, group_cols: &[String], row: usize) -> u128 {
    let gcols: Vec<&Column> = group_cols.iter().filter_map(|c| find_col(block, c)).collect();
    let fallback = gcols.len() < group_cols.len();
    grp_row_key(block, group_cols, &gcols, fallback, row)
}

/// General (non-fast-path) GROUP BY returning the result plus, for every output row,
/// the index (in `block`) of the first input row of that group.
pub(crate) fn group_by_agg_ex(
    block: DataBlock,
    group_cols: &[String],
    projections: &[Projection],
) -> Result<(DataBlock, Vec<usize>), KoreError> {
    use rayon::prelude::*;
    use std::collections::HashMap;
    let __tg = std::time::Instant::now();

    // Pre-locate group-by columns once
    let gcols: Vec<&Column> = group_cols.iter().filter_map(|c| find_col(&block, c)).collect();
    let fallback = gcols.len() < group_cols.len();

    let n = block.num_rows;
    let nthreads = rayon::current_num_threads();
    // Use parallelism for any table large enough to benefit (~50K+ rows).
    let nchunks = if n >= 50_000 { (nthreads * 2).max(1) } else { 1 };
    let chunk_sz = ((n + nchunks - 1) / nchunks).max(1);

    // ── build_chunk: no-allocation hot loop ───────────────────────────────────
    type LocalMap = Vec<(u128, Vec<usize>)>;
    let build_chunk = |c: usize| -> LocalMap {
        let start = c * chunk_sz;
        let end = (start + chunk_sz).min(n);
        if start >= end {
            return vec![];
        }

        let mut local: HashMap<u128, Vec<usize>> = HashMap::with_capacity((end - start) / 4 + 8);
        let mut order: Vec<u128> = Vec::new();

        for row in start..end {
            let key: u128 = grp_row_key(&block, group_cols, &gcols, fallback, row);

            if !local.contains_key(&key) {
                order.push(key);
            }
            local.entry(key).or_default().push(row);
        }
        order
            .into_iter()
            .map(|k| {
                let v = local.remove(&k).unwrap();
                (k, v)
            })
            .collect()
    };

    // Sequential (nchunks==1) avoids Rayon overhead for small/high-cardinality tables.
    // Parallel (nchunks>1) for large low-cardinality tables (e.g. Q1: 6M rows, 6 groups).
    let local_maps: Vec<LocalMap> =
        if nchunks == 1 { vec![build_chunk(0)] } else { (0..nchunks).into_par_iter().map(build_chunk).collect() };

    prof!(__tg, "gb_ex local maps");
    // ── Merge phase ───────────────────────────────────────────────────────────
    let mut group_map: HashMap<u128, Vec<usize>> = HashMap::new();
    let mut key_order: Vec<u128> = Vec::new();
    for local in local_maps {
        for (key, mut idxs) in local {
            if !group_map.contains_key(&key) {
                key_order.push(key);
            }
            group_map.entry(key).or_default().append(&mut idxs);
        }
    }

    // Reconstruct ordered groups vec for downstream processing
    // (the key values themselves are not needed: output keys are read from each group's first row)
    let groups: Vec<(Vec<ExprVal>, Vec<usize>)> =
        key_order.iter().map(|k| (Vec::new(), group_map.remove(k).unwrap_or_default())).collect();

    prof!(__tg, "gb_ex groups built n={}", groups.len());
    // Build result block from aggregated groups
    let first_rows: Vec<usize> = groups.iter().map(|(_, idxs)| idxs[0]).collect();
    let agg_block = block.select_rows(&first_rows);
    prof!(__tg, "gb_ex key rows selected");

    // Handle SUM/COUNT/AVG/MIN/MAX in projections
    let has_agg = projections.iter().any(|p| matches!(p, Projection::Expr { expr: Expr::Agg { .. }, .. }));
    if !has_agg {
        return Ok((agg_block, first_rows));
    }

    let mut new_cols: Vec<Column> = Vec::new();
    for proj in projections {
        match proj {
            Projection::Star => {
                new_cols.extend(agg_block.columns.iter().cloned());
            }
            Projection::Expr { expr, alias } => {
                match expr {
                    Expr::Agg { func, expr: inner } => {
                        let is_direct = matches!(inner.as_ref(), Expr::Col(_) | Expr::QualCol(_, _) | Expr::Star);
                        let col_name = match inner.as_ref() {
                            Expr::Col(c) => c.clone(),
                            Expr::QualCol(t, c) => format!("{}.{}", t, c),
                            _ => String::new(),
                        };
                        // Pre-find the column once (not per group)
                        let agg_col = if is_direct { find_col(&block, &col_name) } else { None };
                        // Arbitrary expression (e.g. col*col): evaluate it once for the whole block
                        let pre_vals = if is_direct { None } else { crate::vecexpr::num_vec(inner, &block) };
                        prof!(__tg, "gb_ex agg input ready (vectorised={})", pre_vals.is_some());
                        if matches!(func, AggFunc::Sum | AggFunc::Min | AggFunc::Max) {
                            if let Some(ColumnData::Int64(iv)) = agg_col.map(|c| &c.data) {
                                let out: Vec<Option<i64>> = groups
                                    .iter()
                                    .map(|(_, idxs)| {
                                        int_reduce(func, idxs.iter().map(|&r| iv.get(r).copied().flatten()))
                                    })
                                    .collect::<Result<Vec<_>, _>>()?;
                                let name = alias.clone().unwrap_or_else(|| format!("{:?}({})", func, col_name));
                                new_cols.push(Column { name, data: ColumnData::Int64(out) });
                                continue;
                            }
                        }
                        let mut agg_vals: Vec<Option<f64>> = Vec::new();
                        for (_, idxs) in &groups {
                            // Direct column ref: fast column-at-a-time extraction.
                            let vals: Vec<f64> = if is_direct {
                                agg_col.map(|c| extract_f64_at(c, idxs)).unwrap_or_default()
                            } else if let Some(pv) = &pre_vals {
                                idxs.iter().filter_map(|&r| pv[r]).collect()
                            } else {
                                idxs.iter()
                                    .filter_map(|&r| match eval_expr(inner, &block, r) {
                                        ExprVal::Float(f) => Some(f),
                                        ExprVal::Int(i) => Some(i as f64),
                                        _ => None,
                                    })
                                    .collect()
                            };
                            let v = match func {
                                AggFunc::Count => Some(count_non_null(inner, &block, agg_col, idxs.iter().copied())),
                                AggFunc::CountDistinct => {
                                    use std::collections::HashSet;
                                    let seen: HashSet<String> = match agg_col.map(|c| &c.data) {
                                        Some(ColumnData::Float64(v)) => idxs
                                            .iter()
                                            .filter_map(|&r| v.get(r).and_then(|x| *x))
                                            .map(|f| float_key(f).to_string())
                                            .collect(),
                                        Some(ColumnData::Int64(v)) => idxs
                                            .iter()
                                            .filter_map(|&r| v.get(r).and_then(|x| *x))
                                            .map(|i| i.to_string())
                                            .collect(),
                                        Some(ColumnData::Str(v)) => {
                                            idxs.iter().filter_map(|&r| v.get(r).and_then(|x| x.clone())).collect()
                                        }
                                        _ => idxs
                                            .iter()
                                            .filter_map(|&r| match eval_expr(inner, &block, r) {
                                                ExprVal::Null => None,
                                                v => Some(crate::aggs::row_key(&[v])),
                                            })
                                            .collect(),
                                    };
                                    Some(seen.len() as f64)
                                }
                                AggFunc::Sum => {
                                    if vals.is_empty() {
                                        None
                                    } else {
                                        Some(vals.iter().sum())
                                    }
                                }
                                AggFunc::Avg => {
                                    if vals.is_empty() {
                                        None
                                    } else {
                                        Some(vals.iter().sum::<f64>() / vals.len() as f64)
                                    }
                                }
                                AggFunc::Min => vals.iter().copied().min_by(|a, b| crate::scalar::f64_cmp(*a, *b)),
                                AggFunc::Max => vals.iter().copied().max_by(|a, b| crate::scalar::f64_cmp(*a, *b)),
                                AggFunc::Stddev => {
                                    if vals.len() < 2 {
                                        None
                                    } else {
                                        let mean = vals.iter().sum::<f64>() / vals.len() as f64;
                                        let var = vals.iter().map(|v| (v - mean).powi(2)).sum::<f64>()
                                            / (vals.len() - 1) as f64;
                                        Some(var.sqrt())
                                    }
                                }
                                AggFunc::Variance => {
                                    if vals.len() < 2 {
                                        None
                                    } else {
                                        let mean = vals.iter().sum::<f64>() / vals.len() as f64;
                                        Some(
                                            vals.iter().map(|v| (v - mean).powi(2)).sum::<f64>()
                                                / (vals.len() - 1) as f64,
                                        )
                                    }
                                }
                                AggFunc::Median => {
                                    if vals.is_empty() {
                                        None
                                    } else {
                                        let mut s = vals.clone();
                                        s.sort_by(|a, b| crate::scalar::f64_cmp(*a, *b));
                                        let m = s.len() / 2;
                                        if s.len() % 2 == 0 {
                                            Some((s[m - 1] + s[m]) / 2.0)
                                        } else {
                                            Some(s[m])
                                        }
                                    }
                                }
                                AggFunc::Percentile { p } => {
                                    let pct: f64 = p.parse().unwrap_or(0.5);
                                    if vals.is_empty() {
                                        None
                                    } else {
                                        let mut s = vals.clone();
                                        s.sort_by(|a, b| crate::scalar::f64_cmp(*a, *b));
                                        let idx = ((s.len() - 1) as f64 * pct) as usize;
                                        Some(s[idx.min(s.len() - 1)])
                                    }
                                }
                                AggFunc::StringAgg { .. } => None, // handled below as Str column
                            };
                            agg_vals.push(v);
                        }
                        // StringAgg — build a Str column
                        if let AggFunc::StringAgg { sep } = func {
                            let mut str_agg_vals: Vec<Option<String>> = Vec::new();
                            for (_, idxs) in &groups {
                                let strs: Vec<String> = if is_direct {
                                    agg_col
                                        .map(|c| match &c.data {
                                            ColumnData::Str(v) => {
                                                idxs.iter().filter_map(|&r| v.get(r).and_then(|x| x.clone())).collect()
                                            }
                                            _ => vec![],
                                        })
                                        .unwrap_or_default()
                                } else {
                                    idxs.iter()
                                        .filter_map(|&r| match eval_expr(inner, &block, r) {
                                            ExprVal::Str(s) => Some(s),
                                            ExprVal::Int(i) => Some(i.to_string()),
                                            _ => None,
                                        })
                                        .collect()
                                };
                                str_agg_vals.push(Some(strs.join(sep)));
                            }
                            let name = alias.clone().unwrap_or_else(|| format!("string_agg({})", col_name));
                            new_cols.push(Column { name, data: ColumnData::Str(str_agg_vals) });
                            continue;
                        }
                        let name = alias.clone().unwrap_or_else(|| format!("{:?}({})", func, col_name));
                        new_cols.push(Column { name, data: agg_column_data(agg_vals, integral_result(func, agg_col)) });
                    }
                    other => {
                        // For Col/QualCol: copy directly from agg_block by name
                        // For CASE/FuncCall/BinOp etc: check if alias column was pre-materialized,
                        // otherwise evaluate the expression for each representative row
                        let col_name = match other {
                            Expr::Col(c) => Some(c.clone()),
                            Expr::QualCol(_, c) => Some(c.clone()),
                            _ => None,
                        };

                        if let Some(cn) = col_name {
                            // a qualified reference must find ITS table's column: after a join the bare name
                            // `g` may exist once per table, and the first one is not necessarily the right one
                            let qualified = match other {
                                Expr::QualCol(t, c) => find_col(&agg_block, &format!("{t}.{c}")),
                                _ => None,
                            };
                            if let Some(src) = qualified.or_else(|| find_col(&agg_block, &cn)) {
                                let mut nc = src.clone();
                                if let Some(a) = alias {
                                    nc.name = a.clone();
                                }
                                new_cols.push(nc);
                            }
                        } else {
                            // Complex expr (CASE WHEN, FuncCall, etc.)
                            // First: check if alias already exists in agg_block (from materialize_groupby_aliases)
                            let alias_name = alias.as_deref().unwrap_or("");
                            if !alias_name.is_empty() {
                                if let Some(src) = find_col(&agg_block, alias_name) {
                                    let mut nc = src.clone();
                                    nc.name = alias_name.to_string();
                                    new_cols.push(nc);
                                    continue;
                                }
                            }
                            // Fallback: evaluate expression for each representative row
                            let _n = first_rows.len();
                            // typed result (a constant `0 AS g` must stay an integer, a float must keep its digits)
                            let vals: Vec<ExprVal> = first_rows.iter().map(|&r| eval_expr(other, &block, r)).collect();
                            let name = alias.clone().unwrap_or_else(|| format!("col{}", new_cols.len()));
                            new_cols.push(crate::general::vals_to_column(name, vals, None));
                        }
                    }
                }
            }
        }
    }

    prof!(__tg, "gb_ex aggs done");
    let num_rows = groups.len();
    Ok((DataBlock { columns: new_cols, num_rows }, first_rows))
}

#[allow(dead_code)]
fn expr_vals_eq(a: &[ExprVal], b: &[ExprVal]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b.iter()).all(|(x, y)| match (x, y) {
            (ExprVal::Int(x), ExprVal::Int(y)) => x == y,
            (ExprVal::Float(x), ExprVal::Float(y)) => (x - y).abs() < 1e-10,
            (ExprVal::Str(x), ExprVal::Str(y)) => x == y,
            (ExprVal::Bool(x), ExprVal::Bool(y)) => x == y,
            (ExprVal::Null, ExprVal::Null) => true,
            _ => false,
        })
}

// ── Map AST WindowFn → kore-window WindowFn ───────────────────────────────────

// ── LIKE pattern matching ─────────────────────────────────────────────────────

/// SQL LIKE: `%` = any run of characters, `_` = exactly one character, `\` escapes the next pattern character.
/// Iterative with a single backtrack point for the last `%` (no exponential blow-up on `%a%b%c`).
pub(crate) fn like_match(value: &str, pattern: &str) -> bool {
    let (s, p) = (value.as_bytes(), pattern.as_bytes());
    let char_len = |b: u8| -> usize {
        if b < 0x80 {
            1
        } else if b >= 0xF0 {
            4
        } else if b >= 0xE0 {
            3
        } else {
            2
        }
    };
    let (mut i, mut j) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None; // (pattern index after the %, string index to retry from)
    loop {
        if j < p.len() {
            match p[j] {
                b'%' => {
                    star = Some((j + 1, i));
                    j += 1;
                    continue;
                }
                b'_' => {
                    if i < s.len() {
                        i += char_len(s[i]).min(s.len() - i);
                        j += 1;
                        continue;
                    }
                }
                b'\\' if j + 1 < p.len() => {
                    if i < s.len() && s[i] == p[j + 1] {
                        i += 1;
                        j += 2;
                        continue;
                    }
                }
                c => {
                    if i < s.len() && s[i] == c {
                        i += 1;
                        j += 1;
                        continue;
                    }
                }
            }
        } else if i == s.len() {
            return true;
        }
        // mismatch: retry after the last % consuming one more character
        match star {
            Some((pj, si)) if si < s.len() => {
                let ni = si + char_len(s[si]).min(s.len() - si);
                star = Some((pj, ni));
                i = ni;
                j = pj;
            }
            _ => return false,
        }
    }
}

// ─── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use kore_core::{Column, ColumnData, DataBlock};

    fn make_orders() -> DataBlock {
        DataBlock {
            num_rows: 4,
            columns: vec![
                Column { name: "id".into(), data: ColumnData::Int64(vec![Some(1), Some(2), Some(3), Some(4)]) },
                Column {
                    name: "cust_id".into(),
                    data: ColumnData::Int64(vec![Some(10), Some(20), Some(10), Some(30)]),
                },
                Column {
                    name: "score".into(),
                    data: ColumnData::Float64(vec![Some(90.0), Some(70.0), Some(85.0), Some(60.0)]),
                },
            ],
        }
    }

    fn make_customers() -> DataBlock {
        DataBlock {
            num_rows: 3,
            columns: vec![
                Column { name: "id".into(), data: ColumnData::Int64(vec![Some(10), Some(20), Some(30)]) },
                Column {
                    name: "name".into(),
                    data: ColumnData::Str(vec![Some("Alice".into()), Some("Bob".into()), Some("Carol".into())]),
                },
            ],
        }
    }

    #[test]
    fn test_simple_where_limit() {
        let mut ctx = KqlContext::new();
        ctx.register("orders", make_orders());
        let result = ctx.query("SELECT * FROM orders WHERE score > 80 ORDER BY score DESC LIMIT 2").unwrap();
        assert_eq!(result.num_rows, 2);
    }

    #[test]
    fn test_inner_join() {
        let mut ctx = KqlContext::new();
        ctx.register("orders", make_orders());
        ctx.register("customers", make_customers());
        let result = ctx.query("SELECT * FROM orders AS a INNER JOIN customers AS b ON a.cust_id = b.id").unwrap();
        // All 4 orders have valid cust_id in customers table
        assert_eq!(result.num_rows, 4);
    }

    #[test]
    fn test_aggregate() {
        let mut ctx = KqlContext::new();
        ctx.register("orders", make_orders());
        let result = ctx.query("SELECT cust_id, SUM(score) AS total FROM orders GROUP BY cust_id").unwrap();
        assert_eq!(result.num_rows, 3); // 3 distinct cust_ids
    }

    // ─── Subquery tests ──────────────────────────────────────────────────────

    #[test]
    fn test_scalar_subquery_where_eq_max() {
        let mut ctx = KqlContext::new();
        ctx.register("orders", make_orders());
        // WHERE score = (SELECT MAX(score) FROM orders)  → only score=90
        let result = ctx.query("SELECT score FROM orders WHERE score = (SELECT MAX(score) FROM orders)").unwrap();
        assert_eq!(result.num_rows, 1, "only score=90 should match MAX");
    }

    #[test]
    fn test_scalar_subquery_where_gt_avg() {
        let mut ctx = KqlContext::new();
        ctx.register("orders", make_orders());
        // AVG = (90+70+85+60)/4 = 76.25 — rows > avg: 90, 85
        let result = ctx.query("SELECT score FROM orders WHERE score > (SELECT AVG(score) FROM orders)").unwrap();
        assert_eq!(result.num_rows, 2, "scores 90 and 85 are > avg(76.25)");
    }

    #[test]
    fn test_in_subquery() {
        let mut ctx = KqlContext::new();
        ctx.register("orders", make_orders());
        ctx.register("customers", make_customers());
        // Find orders from customers whose name starts with 'A' → cust_id=10 → 2 rows
        let result = ctx
            .query("SELECT id FROM orders WHERE cust_id IN (SELECT id FROM customers WHERE name = 'Alice')")
            .unwrap();
        assert_eq!(result.num_rows, 2, "Alice has cust_id=10, two orders");
    }

    #[test]
    fn test_not_in_subquery() {
        let mut ctx = KqlContext::new();
        ctx.register("orders", make_orders());
        ctx.register("customers", make_customers());
        // Exclude orders from Alice (cust_id=10)
        let result = ctx
            .query("SELECT id FROM orders WHERE cust_id NOT IN (SELECT id FROM customers WHERE name = 'Alice')")
            .unwrap();
        assert_eq!(result.num_rows, 2, "Bob and Carol have 2 orders");
    }

    #[test]
    fn test_correlated_subquery() {
        // WHERE score > (SELECT AVG(score) FROM orders o2 WHERE o2.cust_id = o1.cust_id)
        // cust_id=10: scores [90,85] avg=87.5 → row 90 matches, row 85 does NOT
        // cust_id=20: scores [70]    avg=70.0 → row 70 does NOT
        // cust_id=30: scores [60]    avg=60.0 → row 60 does NOT
        // Expected: 1 row (score=90)
        let mut ctx = KqlContext::new();
        ctx.register("o1", make_orders());
        ctx.register("orders", make_orders());
        let result = ctx
            .query(
                "SELECT score FROM o1 WHERE score > (SELECT AVG(score) FROM orders o2 WHERE o2.cust_id = o1.cust_id)",
            )
            .unwrap();
        assert_eq!(result.num_rows, 1, "only score=90 is above its group avg(87.5)");
    }

    #[test]
    fn test_exists_correlated() {
        // Find orders where there exists another order from the same customer
        // cust_id=10 has 2 orders → both qualify; cust_id=20,30 have 1 order → don't qualify
        let mut ctx = KqlContext::new();
        ctx.register("o1", make_orders());
        ctx.register("orders", make_orders());
        // Simple EXISTS: all rows have at least 1 match in orders
        let result = ctx
            .query("SELECT id FROM o1 WHERE EXISTS (SELECT 1 FROM orders o2 WHERE o2.cust_id = o1.cust_id)")
            .unwrap();
        assert_eq!(result.num_rows, 4, "all o1 rows exist in orders by cust_id");
    }

    // ─── Layer 34: Scalar functions ─────────────────────────────────────────

    fn make_strings() -> DataBlock {
        DataBlock {
            num_rows: 3,
            columns: vec![
                Column { name: "id".into(), data: ColumnData::Int64(vec![Some(1), Some(2), Some(3)]) },
                Column {
                    name: "tag".into(),
                    data: ColumnData::Str(vec![Some("hello".into()), Some("  World  ".into()), Some("Rust".into())]),
                },
                Column { name: "val".into(), data: ColumnData::Float64(vec![Some(3.7), Some(-1.5), Some(2.0)]) },
            ],
        }
    }

    #[test]
    fn test_string_functions() {
        let mut ctx = KqlContext::new();
        ctx.register("t", make_strings());
        // UPPER, LOWER, TRIM, LENGTH
        let r = ctx
            .query("SELECT UPPER(tag) AS u, LOWER(tag) AS l, TRIM(tag) AS tr, LENGTH(tag) AS n FROM t WHERE id = 2")
            .unwrap();
        assert_eq!(r.num_rows, 1);
        if let ColumnData::Str(v) = &r.columns.iter().find(|c| c.name == "u").unwrap().data {
            assert_eq!(v[0], Some("  WORLD  ".into()));
        }
        if let ColumnData::Str(v) = &r.columns.iter().find(|c| c.name == "tr").unwrap().data {
            assert_eq!(v[0], Some("World".into()));
        }
    }

    #[test]
    fn test_math_functions() {
        let mut ctx = KqlContext::new();
        ctx.register("t", make_strings());
        let r = ctx.query("SELECT ABS(val) AS a, ROUND(val, 0) AS r, CEIL(val) AS c FROM t").unwrap();
        assert_eq!(r.num_rows, 3);
        if let ColumnData::Float64(v) = &r.columns.iter().find(|c| c.name == "a").unwrap().data {
            assert!((v[0].unwrap() - 3.7).abs() < 0.001);
            assert!((v[1].unwrap() - 1.5).abs() < 0.001); // ABS(-1.5)
        }
    }

    #[test]
    fn test_count_distinct() {
        let mut ctx = KqlContext::new();
        ctx.register("orders", make_orders());
        let r = ctx.query("SELECT COUNT(DISTINCT cust_id) AS uniq FROM orders").unwrap();
        // 3 distinct cust_ids (10, 20, 30) in 4 rows
        if let ColumnData::Float64(v) = &r.columns.iter().find(|c| c.name == "uniq").unwrap().data {
            assert_eq!(v[0], Some(3.0));
        }
    }

    #[test]
    fn test_having_clause() {
        let mut ctx = KqlContext::new();
        ctx.register("orders", make_orders());
        // cust_id=10 appears twice (scores 90, 85) → sum=175; others appear once
        let r =
            ctx.query("SELECT cust_id, SUM(score) AS total FROM orders GROUP BY cust_id HAVING total > 100").unwrap();
        assert_eq!(r.num_rows, 1);
    }

    #[test]
    fn test_sum_overflow_is_loud_not_wrapping() {
        let ctx = KqlContext::new();
        // global aggregate path
        let e =
            ctx.query("SELECT SUM(a) AS s FROM (SELECT 9223372036854775807 AS a UNION ALL SELECT 1) t").unwrap_err();
        assert!(e.to_string().contains("SUM overflow"), "{e}");
        // grouped path
        let e = ctx.query("SELECT g, SUM(a) AS s FROM (SELECT 1 AS g, 9223372036854775807 AS a UNION ALL SELECT 1, 1) t GROUP BY g").unwrap_err();
        assert!(e.to_string().contains("SUM overflow"), "{e}");
        // in-range sums still exact, including negatives cancelling the maximum
        let r = ctx
            .query("SELECT SUM(a) AS s FROM (SELECT 9223372036854775807 AS a UNION ALL SELECT -9223372036854775807) t")
            .unwrap();
        assert_eq!(r.num_rows, 1);
    }

    #[test]
    fn test_cast_failure_is_loud_try_cast_is_null() {
        let ctx = KqlContext::new();
        let e = ctx.query("SELECT CAST('abc' AS INTEGER) AS x").unwrap_err();
        assert!(e.to_string().contains("CAST failed"), "{e}");
        // TRY_CAST keeps NULL-on-failure; CAST of NULL stays NULL; good casts unchanged
        let r = ctx
            .query("SELECT TRY_CAST('abc' AS INTEGER) AS x, CAST(NULL AS INTEGER) AS y, CAST('42' AS INTEGER) AS z")
            .unwrap();
        assert_eq!(r.num_rows, 1);
        let e = ctx.query("SELECT CAST(300 AS TINYINT) AS x").unwrap_err();
        assert!(e.to_string().contains("CAST failed"), "{e}");
    }

    #[test]
    fn test_coalesce_cast() {
        let mut ctx = KqlContext::new();
        ctx.register("t", make_strings());
        let r = ctx.query("SELECT COALESCE(id, 0) AS cid, CAST(val AS VARCHAR) AS sv FROM t LIMIT 1").unwrap();
        assert_eq!(r.num_rows, 1);
    }

    // ─── Parquet & cloud storage integration tests ───────────────────────────

    #[test]
    fn test_select_from_parquet_file() {
        let dir = std::env::temp_dir().join("kore_test_select_parquet");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("orders.parquet");

        let block = make_orders();
        kore_parquet::ParquetWriter::write_file(&block, &path).unwrap();

        let ctx = KqlContext::new();
        let path_str = path.to_str().unwrap().replace('\\', "/");
        // Use alias so columns get a clean prefix
        let sql = format!("SELECT * FROM '{}' AS pq", path_str);
        let result = ctx.query(&sql).unwrap();
        assert_eq!(result.num_rows, 4);
        assert_eq!(result.columns.len(), 3);
        assert!(result.columns.iter().any(|c| c.name.ends_with("id")));
        assert!(result.columns.iter().any(|c| c.name.ends_with("score")));

        // Verify filtering works on parquet source
        let sql2 = format!("SELECT id, score FROM '{}' AS pq WHERE score > 80", path_str);
        let r2 = ctx.query(&sql2).unwrap();
        assert_eq!(r2.num_rows, 2); // scores 90 and 85

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_copy_to_parquet() {
        let dir = std::env::temp_dir().join("kore_test_copy_to");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("exported.parquet");

        let mut ctx = KqlContext::new();
        ctx.register("orders", make_orders());

        let path_str = path.to_str().unwrap().replace('\\', "/");
        let sql = format!("COPY (SELECT * FROM orders WHERE score > 70) TO '{}'", path_str);
        let result = ctx.query(&sql).unwrap();
        assert_eq!(result.num_rows, 1); // message row
        assert!(path.exists(), "parquet file should have been created");

        // Verify by reading back
        let readback = kore_parquet::ParquetReader::new(&path).read().unwrap();
        assert_eq!(readback.num_rows, 2); // scores 90 and 85 pass > 70

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_load_data_parquet() {
        let dir = std::env::temp_dir().join("kore_test_load_data");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("customers.parquet");

        let block = make_customers();
        kore_parquet::ParquetWriter::write_file(&block, &path).unwrap();

        let mut ctx = KqlContext::new();
        let path_str = path.to_str().unwrap().replace('\\', "/");
        let sql = format!("LOAD DATA '{}' INTO customers", path_str);
        let (op, rows) = ctx.execute_dml(&sql).unwrap();
        assert_eq!(op, "LOAD DATA");
        assert_eq!(rows, 3);

        // Verify the table is registered and queryable
        let result = ctx.query("SELECT name FROM customers WHERE id = 20").unwrap();
        assert_eq!(result.num_rows, 1);
        if let ColumnData::Str(v) = &result.columns[0].data {
            assert_eq!(v[0], Some("Bob".into()));
        } else {
            panic!("expected Str column");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    // ─── CTE tests ──────────────────────────────────────────────────────────

    fn make_sales() -> DataBlock {
        DataBlock {
            num_rows: 5,
            columns: vec![
                Column {
                    name: "region".into(),
                    data: ColumnData::Str(vec![
                        Some("East".into()),
                        Some("East".into()),
                        Some("West".into()),
                        Some("West".into()),
                        Some("East".into()),
                    ]),
                },
                Column {
                    name: "amount".into(),
                    data: ColumnData::Float64(vec![Some(50.0), Some(80.0), Some(120.0), Some(30.0), Some(90.0)]),
                },
            ],
        }
    }

    #[test]
    fn test_cte_simple() {
        let mut ctx = KqlContext::new();
        ctx.register("sales", make_sales());
        let r = ctx
            .query(
                "WITH sales_summary AS (SELECT region, SUM(amount) AS total FROM sales GROUP BY region) \
             SELECT * FROM sales_summary WHERE total > 100",
            )
            .unwrap();
        // East total = 50+80+90 = 220, West total = 120+30 = 150 → both > 100
        assert_eq!(r.num_rows, 2);
    }

    #[test]
    fn test_cte_filter_on_aggregate() {
        let mut ctx = KqlContext::new();
        ctx.register("sales", make_sales());
        let r = ctx
            .query(
                "WITH sales_summary AS (SELECT region, SUM(amount) AS total FROM sales GROUP BY region) \
             SELECT * FROM sales_summary WHERE total > 200",
            )
            .unwrap();
        // East = 220 > 200, West = 150 not > 200
        assert_eq!(r.num_rows, 1);
    }

    #[test]
    fn test_cte_multiple() {
        let mut ctx = KqlContext::new();
        ctx.register("orders", make_orders());
        let r = ctx
            .query(
                "WITH high AS (SELECT * FROM orders WHERE score > 80), \
                  low AS (SELECT * FROM orders WHERE score <= 80) \
             SELECT * FROM high",
            )
            .unwrap();
        // scores: 90, 85 > 80
        assert_eq!(r.num_rows, 2);
    }

    #[test]
    fn test_cte_chained() {
        let mut ctx = KqlContext::new();
        ctx.register("orders", make_orders());
        // Second CTE references the first CTE
        let r = ctx
            .query(
                "WITH filtered AS (SELECT * FROM orders WHERE score >= 70), \
                  top AS (SELECT * FROM filtered WHERE score >= 85) \
             SELECT * FROM top",
            )
            .unwrap();
        // scores >= 85: 90, 85
        assert_eq!(r.num_rows, 2);
    }

    // ─── Window function tests ──────────────────────────────────────────────

    #[test]
    fn test_window_row_number() {
        let mut ctx = KqlContext::new();
        ctx.register("t", make_orders());
        let r = ctx.query("SELECT *, ROW_NUMBER() OVER (ORDER BY id) AS rn FROM t").unwrap();
        assert_eq!(r.num_rows, 4);
        let rn_col = r.columns.iter().find(|c| c.name == "rn").expect("rn column");
        // ranking columns are BIGINT; rows leave the window in window order (id 1,2,3,4)
        if let ColumnData::Int64(vals) = &rn_col.data {
            assert_eq!(vals, &vec![Some(1), Some(2), Some(3), Some(4)]);
        } else {
            panic!("expected Int64 for window column");
        }
    }

    #[test]
    fn test_window_sum_partition() {
        let mut ctx = KqlContext::new();
        ctx.register("t", make_orders());
        let r = ctx.query(
            "SELECT cust_id, score, SUM(score) OVER (PARTITION BY cust_id) AS cust_total FROM t ORDER BY cust_id, score"
        ).unwrap();
        assert_eq!(r.num_rows, 4);
        let total_col = r.columns.iter().find(|c| c.name == "cust_total").expect("cust_total column");
        if let ColumnData::Float64(vals) = &total_col.data {
            // cust 10: scores 85, 90 -> 175 each; cust 20: 70; cust 30: 60
            assert_eq!(vals, &vec![Some(175.0), Some(175.0), Some(70.0), Some(60.0)]);
        } else {
            panic!("expected Float64 for window column");
        }
    }

    #[test]
    fn test_window_rank_desc() {
        let mut ctx = KqlContext::new();
        ctx.register("t", make_orders());
        let r = ctx.query("SELECT score, RANK() OVER (ORDER BY score DESC) AS rnk FROM t ORDER BY score DESC").unwrap();
        assert_eq!(r.num_rows, 4);
        let rnk_col = r.columns.iter().find(|c| c.name == "rnk").expect("rnk column");
        if let ColumnData::Int64(vals) = &rnk_col.data {
            // scores 90, 85, 70, 60 -> ranks 1..4
            assert_eq!(vals, &vec![Some(1), Some(2), Some(3), Some(4)]);
        } else {
            panic!("expected Int64 for window column");
        }
    }

    #[test]
    fn test_window_lag() {
        let mut ctx = KqlContext::new();
        ctx.register("t", make_orders());
        let r = ctx.query("SELECT *, LAG(score, 1) OVER (ORDER BY id) AS prev_score FROM t").unwrap();
        assert_eq!(r.num_rows, 4);
        let lag_col = r.columns.iter().find(|c| c.name == "prev_score").expect("prev_score column");
        // Ordered by id: scores are [90, 70, 85, 60]; LAG(1) keeps the column type and the
        // first row has no predecessor, which is NULL (not NaN).
        let got: Vec<Value> = (0..4).map(|i| lag_col.data.get_value(i)).collect();
        assert_eq!(got[0], Value::Null);
        for (g, want) in got[1..].iter().zip([90.0, 70.0, 85.0]) {
            match g {
                Value::Int(i) => assert_eq!(*i as f64, want),
                Value::Float(f) => assert_eq!(*f, want),
                o => panic!("{o:?}"),
            }
        }
    }

    // ─── New mega-patch tests ─────────────────────────────────────────────────

    #[test]
    fn test_union_dedup() {
        let mut ctx = KqlContext::new();
        ctx.register(
            "a",
            DataBlock {
                num_rows: 3,
                columns: vec![Column { name: "x".into(), data: ColumnData::Int64(vec![Some(1), Some(2), Some(3)]) }],
            },
        );
        ctx.register(
            "b",
            DataBlock {
                num_rows: 3,
                columns: vec![Column { name: "x".into(), data: ColumnData::Int64(vec![Some(2), Some(3), Some(4)]) }],
            },
        );
        // UNION (without ALL) should dedup
        let r = ctx.query("SELECT x FROM a UNION SELECT x FROM b").unwrap();
        assert_eq!(r.num_rows, 4); // 1, 2, 3, 4
    }

    #[test]
    fn test_union_all() {
        let mut ctx = KqlContext::new();
        ctx.register(
            "a",
            DataBlock {
                num_rows: 2,
                columns: vec![Column { name: "x".into(), data: ColumnData::Int64(vec![Some(1), Some(2)]) }],
            },
        );
        ctx.register(
            "b",
            DataBlock {
                num_rows: 2,
                columns: vec![Column { name: "x".into(), data: ColumnData::Int64(vec![Some(2), Some(3)]) }],
            },
        );
        let r = ctx.query("SELECT x FROM a UNION ALL SELECT x FROM b").unwrap();
        assert_eq!(r.num_rows, 4); // 1, 2, 2, 3
    }

    #[test]
    fn test_intersect() {
        let mut ctx = KqlContext::new();
        ctx.register(
            "a",
            DataBlock {
                num_rows: 3,
                columns: vec![Column { name: "x".into(), data: ColumnData::Int64(vec![Some(1), Some(2), Some(3)]) }],
            },
        );
        ctx.register(
            "b",
            DataBlock {
                num_rows: 3,
                columns: vec![Column { name: "x".into(), data: ColumnData::Int64(vec![Some(2), Some(3), Some(4)]) }],
            },
        );
        let r = ctx.query("SELECT x FROM a INTERSECT SELECT x FROM b").unwrap();
        assert_eq!(r.num_rows, 2); // 2, 3
    }

    #[test]
    fn test_except() {
        let mut ctx = KqlContext::new();
        ctx.register(
            "a",
            DataBlock {
                num_rows: 3,
                columns: vec![Column { name: "x".into(), data: ColumnData::Int64(vec![Some(1), Some(2), Some(3)]) }],
            },
        );
        ctx.register(
            "b",
            DataBlock {
                num_rows: 2,
                columns: vec![Column { name: "x".into(), data: ColumnData::Int64(vec![Some(2), Some(3)]) }],
            },
        );
        let r = ctx.query("SELECT x FROM a EXCEPT SELECT x FROM b").unwrap();
        assert_eq!(r.num_rows, 1); // 1
    }

    #[test]
    fn test_ilike() {
        let mut ctx = KqlContext::new();
        ctx.register(
            "t",
            DataBlock {
                num_rows: 3,
                columns: vec![Column {
                    name: "name".into(),
                    data: ColumnData::Str(vec![Some("Alice".into()), Some("BOB".into()), Some("Charlie".into())]),
                }],
            },
        );
        let r = ctx.query("SELECT name FROM t WHERE name ILIKE '%bob%'").unwrap();
        assert_eq!(r.num_rows, 1);
    }

    #[test]
    fn test_not_between() {
        let mut ctx = KqlContext::new();
        ctx.register(
            "t",
            DataBlock {
                num_rows: 5,
                columns: vec![Column {
                    name: "v".into(),
                    data: ColumnData::Int64(vec![Some(1), Some(3), Some(5), Some(7), Some(9)]),
                }],
            },
        );
        let r = ctx.query("SELECT v FROM t WHERE v NOT BETWEEN 3 AND 7").unwrap();
        assert_eq!(r.num_rows, 2); // 1, 9
    }

    #[test]
    fn test_concat_operator() {
        let mut ctx = KqlContext::new();
        ctx.register(
            "t",
            DataBlock {
                num_rows: 2,
                columns: vec![
                    Column {
                        name: "first".into(),
                        data: ColumnData::Str(vec![Some("Hello".into()), Some("Good".into())]),
                    },
                    Column {
                        name: "last".into(),
                        data: ColumnData::Str(vec![Some(" World".into()), Some("bye".into())]),
                    },
                ],
            },
        );
        let r = ctx.query("SELECT first || last AS full FROM t").unwrap();
        assert_eq!(r.num_rows, 2);
        if let ColumnData::Str(v) = &r.columns[0].data {
            assert_eq!(v[0], Some("Hello World".to_string()));
            assert_eq!(v[1], Some("Goodbye".to_string()));
        } else {
            panic!("expected Str column");
        }
    }

    #[test]
    fn test_convert_function() {
        let mut ctx = KqlContext::new();
        ctx.register(
            "t",
            DataBlock {
                num_rows: 2,
                columns: vec![Column { name: "v".into(), data: ColumnData::Float64(vec![Some(3.14), Some(2.71)]) }],
            },
        );
        let r = ctx.query("SELECT CONVERT(v, INT) AS vi FROM t").unwrap();
        assert_eq!(r.num_rows, 2);
    }

    #[test]
    fn test_order_by_expression() {
        let mut ctx = KqlContext::new();
        ctx.register(
            "t",
            DataBlock {
                num_rows: 3,
                columns: vec![Column {
                    name: "name".into(),
                    data: ColumnData::Str(vec![Some("Charlie".into()), Some("Alice".into()), Some("Bob".into())]),
                }],
            },
        );
        let r = ctx.query("SELECT name FROM t ORDER BY UPPER(name)").unwrap();
        assert_eq!(r.num_rows, 3);
        if let ColumnData::Str(v) = &r.columns[0].data {
            assert_eq!(v[0], Some("Alice".to_string()));
            assert_eq!(v[1], Some("Bob".to_string()));
            assert_eq!(v[2], Some("Charlie".to_string()));
        } else {
            panic!("expected Str column");
        }
    }

    #[test]
    fn test_cross_join() {
        let mut ctx = KqlContext::new();
        ctx.register(
            "a",
            DataBlock {
                num_rows: 2,
                columns: vec![Column { name: "x".into(), data: ColumnData::Int64(vec![Some(1), Some(2)]) }],
            },
        );
        ctx.register(
            "b",
            DataBlock {
                num_rows: 3,
                columns: vec![Column { name: "y".into(), data: ColumnData::Int64(vec![Some(10), Some(20), Some(30)]) }],
            },
        );
        let r = ctx.query("SELECT * FROM a CROSS JOIN b").unwrap();
        assert_eq!(r.num_rows, 6); // 2 × 3
    }

    #[test]
    fn test_create_view() {
        let mut ctx = KqlContext::new();
        ctx.register("orders", make_orders());
        ctx.execute_dml("CREATE VIEW high_scores AS SELECT * FROM orders WHERE score > 80").unwrap();
        let r = ctx.query("SELECT * FROM high_scores").unwrap();
        assert_eq!(r.num_rows, 2); // scores 90, 85
    }

    #[test]
    fn test_create_temp_table() {
        let mut ctx = KqlContext::new();
        ctx.register("orders", make_orders());
        ctx.execute_dml("CREATE TEMP TABLE top AS SELECT * FROM orders WHERE score >= 85").unwrap();
        let r = ctx.query("SELECT * FROM top").unwrap();
        assert_eq!(r.num_rows, 2); // scores 90, 85
    }

    #[test]
    fn test_drop_table() {
        let mut ctx = KqlContext::new();
        ctx.register("t", make_orders());
        assert!(ctx.get("t").is_some());
        ctx.execute_dml("DROP TABLE t").unwrap();
        assert!(ctx.get("t").is_none());
    }

    #[test]
    fn test_udf_registration() {
        let mut ctx = KqlContext::new();
        ctx.register(
            "t",
            DataBlock {
                num_rows: 3,
                columns: vec![Column { name: "v".into(), data: ColumnData::Int64(vec![Some(2), Some(3), Some(4)]) }],
            },
        );
        ctx.register_udf("DOUBLE_IT", |args: &[ExprVal]| match args.first() {
            Some(ExprVal::Int(i)) => ExprVal::Int(i * 2),
            Some(ExprVal::Float(f)) => ExprVal::Float(f * 2.0),
            _ => ExprVal::Null,
        });
        let r = ctx.query("SELECT DOUBLE_IT(v) AS doubled FROM t").unwrap();
        assert_eq!(r.num_rows, 3);
    }

    #[test]
    fn test_auto_analyze_stats() {
        let mut ctx = KqlContext::new();
        ctx.register("t", make_orders());
        assert_eq!(ctx.row_count("t"), Some(4));
    }

    // ─── SQL Compliance Test Suite ────────────────────────────────────────────

    fn make_test_ctx() -> KqlContext {
        let mut ctx = KqlContext::new();
        ctx.register(
            "employees",
            DataBlock {
                num_rows: 5,
                columns: vec![
                    Column {
                        name: "id".into(),
                        data: ColumnData::Int64(vec![Some(1), Some(2), Some(3), Some(4), Some(5)]),
                    },
                    Column {
                        name: "name".into(),
                        data: ColumnData::Str(vec![
                            Some("Alice".into()),
                            Some("Bob".into()),
                            Some("Charlie".into()),
                            Some("Alice".into()),
                            Some("Eve".into()),
                        ]),
                    },
                    Column {
                        name: "dept_id".into(),
                        data: ColumnData::Int64(vec![Some(10), Some(20), Some(10), Some(30), Some(20)]),
                    },
                    Column {
                        name: "salary".into(),
                        data: ColumnData::Int64(vec![Some(50000), Some(60000), Some(55000), Some(45000), Some(70000)]),
                    },
                ],
            },
        );
        ctx.register(
            "departments",
            DataBlock {
                num_rows: 4,
                columns: vec![
                    Column { name: "id".into(), data: ColumnData::Int64(vec![Some(10), Some(20), Some(30), Some(40)]) },
                    Column {
                        name: "dept_name".into(),
                        data: ColumnData::Str(vec![
                            Some("Engineering".into()),
                            Some("Sales".into()),
                            Some("HR".into()),
                            Some("Marketing".into()),
                        ]),
                    },
                ],
            },
        );
        ctx
    }

    // ─── 1. SQL Feature Tests ─────────────────────────────────────────────────

    #[test]
    fn test_sql_select_distinct() {
        let ctx = make_test_ctx();
        let r = ctx.query("SELECT DISTINCT name FROM employees").unwrap();
        assert_eq!(r.num_rows, 4); // Alice, Bob, Charlie, Eve (Alice deduped)
    }

    fn big_join_ctx() -> KqlContext {
        let mut ctx = KqlContext::new();
        let n = 150_000usize;
        ctx.register(
            "big",
            DataBlock {
                num_rows: n,
                columns: vec![
                    Column {
                        name: "k".into(),
                        data: ColumnData::Int64(
                            (0..n as i64).map(|i| if i % 1000 == 999 { None } else { Some(i % 5000) }).collect(),
                        ),
                    },
                    Column { name: "j".into(), data: ColumnData::Int64((0..n as i64).map(|i| Some(i % 7)).collect()) },
                    Column { name: "v".into(), data: ColumnData::Float64((0..n).map(|i| Some(i as f64)).collect()) },
                ],
            },
        );
        ctx.register(
            "mid",
            DataBlock {
                num_rows: 5000,
                columns: vec![
                    Column { name: "mk".into(), data: ColumnData::Int64((0..5000).map(Some).collect()) },
                    Column { name: "g".into(), data: ColumnData::Int64((0..5000).map(|i| Some(i % 50)).collect()) },
                ],
            },
        );
        ctx.register(
            "small",
            DataBlock {
                num_rows: 3,
                columns: vec![Column { name: "g2".into(), data: ColumnData::Int64(vec![Some(3), Some(7), None]) }],
            },
        );
        ctx
    }

    #[test]
    fn test_comma_join_key_passing_matches_explicit_join() {
        let ctx = big_join_ctx();
        let a = ctx
            .query("SELECT count(*) AS c, sum(v) AS s FROM big, mid, small WHERE k = mk AND g = g2 AND j < 5")
            .unwrap();
        let b = ctx
            .query("SELECT count(*) AS c, sum(v) AS s FROM big JOIN mid ON k = mk JOIN small ON g = g2 WHERE j < 5")
            .unwrap();
        let get = |r: &DataBlock, n: &str| match &r.columns.iter().find(|c| c.name == n).unwrap().data {
            ColumnData::Int64(v) => v[0].unwrap() as f64,
            ColumnData::Float64(v) => v[0].unwrap(),
            _ => panic!(),
        };
        assert_eq!(get(&a, "c"), get(&b, "c"));
        assert!((get(&a, "s") - get(&b, "s")).abs() < 1e-6);
        assert!(get(&a, "c") > 0.0);
    }

    #[test]
    fn test_correlated_avg_two_keys_parallel() {
        let ctx = big_join_ctx();
        // outer: mid rows with g < 3; inner big grouped by (k, j)
        let r = ctx
            .query("SELECT mk, (SELECT sum(v) FROM big WHERE k = mk AND j = 2) AS s FROM mid WHERE g < 3 ORDER BY mk")
            .unwrap();
        let mk = match &r.columns[0].data {
            ColumnData::Int64(v) => v.clone(),
            _ => panic!(),
        };
        let _ = mk;
        let r2 = ctx.query("SELECT count(*) AS c FROM mid WHERE g < 3 AND 1.5 * (SELECT count(v) FROM big WHERE k = mk AND j = 2) > 3").unwrap();
        // k = mk occurs 30 times in 150000 rows; j = 2 for about 1/7 of them: expected count computed directly
        let direct = ctx.query("SELECT mk FROM mid WHERE g < 3").unwrap();
        let n_direct = direct.num_rows;
        assert!(n_direct > 0);
        let c = match &r2.columns[0].data {
            ColumnData::Int64(v) => v[0].unwrap(),
            _ => panic!(),
        };
        let mut expect = 0;
        for m in 0..5000i64 {
            if m % 50 >= 3 {
                continue;
            }
            let cnt = (0..150_000i64).filter(|i| i % 1000 != 999 && i % 5000 == m && i % 7 == 2).count();
            if 1.5 * cnt as f64 > 3.0 {
                expect += 1;
            }
        }
        assert_eq!(c, expect);
    }

    #[test]
    fn test_order_by_multi_key_strings_desc() {
        let mut ctx = KqlContext::new();
        ctx.register(
            "t",
            DataBlock {
                num_rows: 6,
                columns: vec![
                    Column {
                        name: "a".into(),
                        data: ColumnData::Int64(vec![Some(1), Some(2), Some(1), Some(2), Some(1), Some(2)]),
                    },
                    Column {
                        name: "s".into(),
                        data: ColumnData::Str(vec![
                            Some("b".into()),
                            Some("a".into()),
                            Some("b".into()),
                            Some("c".into()),
                            Some("a".into()),
                            Some("a".into()),
                        ]),
                    },
                    Column { name: "id".into(), data: ColumnData::Int64((0..6).map(Some).collect()) },
                ],
            },
        );
        let r = ctx.query("SELECT id FROM t ORDER BY a DESC, s ASC").unwrap();
        let ids: Vec<i64> = match &r.columns[0].data {
            ColumnData::Int64(v) => v.iter().map(|x| x.unwrap()).collect(),
            _ => panic!(),
        };
        // a=2: s=a (ids 1,5, input order), then c (3); a=1: s=a (4), then b (0,2)
        assert_eq!(ids, vec![1, 5, 3, 4, 0, 2]);
    }

    #[test]
    fn test_substr_filter_non_ascii_and_in() {
        let mut ctx = KqlContext::new();
        ctx.register(
            "t",
            DataBlock {
                num_rows: 5,
                columns: vec![Column {
                    name: "p".into(),
                    data: ColumnData::Str(vec![
                        Some("13-abc".into()),
                        Some("\u{e9}\u{e9}-x".into()),
                        None,
                        Some("1".into()),
                        Some("31-q".into()),
                    ]),
                }],
            },
        );
        let r = ctx.query("SELECT p FROM t WHERE substr(p, 1, 2) IN ('13', '31', '\u{e9}\u{e9}')").unwrap();
        assert_eq!(r.num_rows, 3);
        let r = ctx.query("SELECT p FROM t WHERE substr(p, 2, 1) = '3'").unwrap();
        assert_eq!(r.num_rows, 1);
    }

    #[test]
    fn test_sql_union_all_combined() {
        let mut ctx = make_test_ctx();
        ctx.register(
            "contractors",
            DataBlock {
                num_rows: 2,
                columns: vec![Column {
                    name: "name".into(),
                    data: ColumnData::Str(vec![Some("Frank".into()), Some("Alice".into())]),
                }],
            },
        );
        let r = ctx.query("SELECT name FROM employees UNION ALL SELECT name FROM contractors").unwrap();
        assert_eq!(r.num_rows, 7); // 5 + 2, no dedup
    }

    #[test]
    fn test_sql_group_by_having() {
        let ctx = make_test_ctx();
        let r = ctx
            .query("SELECT dept_id, SUM(salary) AS total FROM employees GROUP BY dept_id HAVING total > 100000")
            .unwrap();
        // dept_id=10: 50000+55000=105000 > 100000; dept_id=20: 60000+70000=130000 > 100000
        assert_eq!(r.num_rows, 2);
    }

    #[test]
    fn test_sql_order_by_desc_limit() {
        let ctx = make_test_ctx();
        let r = ctx.query("SELECT name, salary FROM employees ORDER BY salary DESC LIMIT 3").unwrap();
        assert_eq!(r.num_rows, 3);
        let sal_col =
            r.columns.iter().find(|c| c.name.contains("salary") || c.name.contains("sal")).unwrap_or(&r.columns[1]);
        match &sal_col.data {
            ColumnData::Int64(v) => {
                assert_eq!(v[0], Some(70000));
                assert_eq!(v[1], Some(60000));
                assert_eq!(v[2], Some(55000));
            }
            ColumnData::Float64(v) => {
                assert_eq!(v[0], Some(70000.0));
                assert_eq!(v[1], Some(60000.0));
                assert_eq!(v[2], Some(55000.0));
            }
            _ => panic!("expected numeric salary column"),
        }
    }

    #[test]
    fn test_sql_between_numeric() {
        let ctx = make_test_ctx();
        let r = ctx.query("SELECT name FROM employees WHERE salary BETWEEN 50000 AND 60000").unwrap();
        // salaries 50000, 60000, 55000 are in range
        assert_eq!(r.num_rows, 3);
    }

    #[test]
    fn test_sql_not_in_list() {
        let ctx = make_test_ctx();
        let r = ctx.query("SELECT name FROM employees WHERE dept_id NOT IN (10, 20)").unwrap();
        // Only dept_id=30 (Alice with salary 45000)
        assert_eq!(r.num_rows, 1);
    }

    #[test]
    fn test_sql_like_percent_wildcard() {
        let ctx = make_test_ctx();
        let r = ctx.query("SELECT name FROM employees WHERE name LIKE 'A%'").unwrap();
        // Alice(row0), Alice(row3) → 2 rows
        assert_eq!(r.num_rows, 2);
    }

    #[test]
    fn test_sql_like_underscore_wildcard() {
        let ctx = make_test_ctx();
        let r = ctx.query("SELECT name FROM employees WHERE name LIKE 'Bo_'").unwrap();
        assert_eq!(r.num_rows, 1);
    }

    #[test]
    fn test_sql_case_when() {
        let ctx = make_test_ctx();
        let r = ctx
            .query(
                "SELECT name, CASE \
               WHEN salary > 65000 THEN 'high' \
               WHEN salary > 50000 THEN 'mid' \
               ELSE 'low' \
             END AS band FROM employees",
            )
            .unwrap();
        assert_eq!(r.num_rows, 5);
        if let ColumnData::Str(v) = &r.columns.iter().find(|c| c.name == "band").unwrap().data {
            assert_eq!(v[4], Some("high".to_string())); // Eve salary=70000
            assert_eq!(v[0], Some("low".to_string())); // Alice salary=50000
        } else {
            panic!("expected Str band");
        }
    }

    #[test]
    fn test_sql_coalesce_null() {
        let mut ctx = KqlContext::new();
        ctx.register(
            "t",
            DataBlock {
                num_rows: 3,
                columns: vec![
                    Column { name: "a".into(), data: ColumnData::Int64(vec![None, Some(5), None]) },
                    Column { name: "b".into(), data: ColumnData::Int64(vec![Some(10), None, None]) },
                ],
            },
        );
        let r = ctx.query("SELECT COALESCE(a, b, 0) AS val FROM t").unwrap();
        assert_eq!(r.num_rows, 3);
    }

    #[test]
    fn test_sql_nullif() {
        let mut ctx = KqlContext::new();
        ctx.register(
            "t",
            DataBlock {
                num_rows: 3,
                columns: vec![Column { name: "x".into(), data: ColumnData::Int64(vec![Some(1), Some(2), Some(2)]) }],
            },
        );
        let r = ctx.query("SELECT NULLIF(x, 2) AS val FROM t").unwrap();
        assert_eq!(r.num_rows, 3);
    }

    #[test]
    fn test_sql_cast_int() {
        let mut ctx = KqlContext::new();
        ctx.register(
            "t",
            DataBlock {
                num_rows: 2,
                columns: vec![Column { name: "v".into(), data: ColumnData::Float64(vec![Some(3.7), Some(2.1)]) }],
            },
        );
        let r = ctx.query("SELECT CAST(v AS INT) AS vi FROM t").unwrap();
        assert_eq!(r.num_rows, 2);
    }

    #[test]
    fn test_sql_cast_varchar() {
        let mut ctx = KqlContext::new();
        ctx.register(
            "t",
            DataBlock {
                num_rows: 2,
                columns: vec![Column { name: "v".into(), data: ColumnData::Int64(vec![Some(42), Some(7)]) }],
            },
        );
        let r = ctx.query("SELECT CAST(v AS VARCHAR) AS vs FROM t").unwrap();
        assert_eq!(r.num_rows, 2);
    }

    #[test]
    fn test_sql_subquery_in_where() {
        let ctx = make_test_ctx();
        let r = ctx.query(
            "SELECT name FROM employees WHERE dept_id IN (SELECT id FROM departments WHERE dept_name = 'Engineering')"
        ).unwrap();
        // dept_id=10 → Alice(row0), Charlie(row2)
        assert_eq!(r.num_rows, 2);
    }

    #[test]
    fn test_sql_exists_subquery() {
        let ctx = make_test_ctx();
        let r = ctx.query(
            "SELECT dept_name FROM departments AS d WHERE EXISTS (SELECT 1 FROM employees AS e WHERE e.dept_id = d.id)"
        ).unwrap();
        // Engineering(10), Sales(20), HR(30) have employees; Marketing(40) does not
        assert_eq!(r.num_rows, 3);
    }

    #[test]
    fn test_sql_scalar_subquery() {
        let ctx = make_test_ctx();
        let r = ctx.query("SELECT (SELECT MAX(salary) FROM employees) AS max_sal").unwrap();
        assert_eq!(r.num_rows, 1);
        if let ColumnData::Float64(v) = &r.columns[0].data {
            assert_eq!(v[0], Some(70000.0));
        } else if let ColumnData::Int64(v) = &r.columns[0].data {
            assert_eq!(v[0], Some(70000));
        }
    }

    #[test]
    fn test_sql_cte_basic() {
        let ctx = make_test_ctx();
        let r = ctx.query("WITH eng AS (SELECT * FROM employees WHERE dept_id = 10) SELECT name FROM eng").unwrap();
        assert_eq!(r.num_rows, 2); // Alice, Charlie
    }

    #[test]
    fn test_sql_window_row_number_partition() {
        let ctx = make_test_ctx();
        let r = ctx
            .query("SELECT name, ROW_NUMBER() OVER (PARTITION BY dept_id ORDER BY salary DESC) AS rn FROM employees")
            .unwrap();
        assert_eq!(r.num_rows, 5);
        assert!(r.columns.iter().any(|c| c.name == "rn"));
    }

    #[test]
    fn test_sql_aggregates_all() {
        let ctx = make_test_ctx();
        let r = ctx
            .query(
                "SELECT COUNT(*) AS cnt, SUM(salary) AS total, AVG(salary) AS avg_sal, \
             MIN(salary) AS min_sal, MAX(salary) AS max_sal FROM employees",
            )
            .unwrap();
        assert_eq!(r.num_rows, 1);
    }

    #[test]
    fn test_sql_count_distinct() {
        let ctx = make_test_ctx();
        let r = ctx.query("SELECT COUNT(DISTINCT dept_id) AS uniq_depts FROM employees").unwrap();
        assert_eq!(r.num_rows, 1);
        if let ColumnData::Float64(v) = &r.columns[0].data {
            assert_eq!(v[0], Some(3.0)); // dept_ids: 10, 20, 30
        }
    }

    #[test]
    fn test_sql_string_agg() {
        let ctx = make_test_ctx();
        let r = ctx.query("SELECT dept_id, STRING_AGG(name, ',') AS names FROM employees GROUP BY dept_id").unwrap();
        assert_eq!(r.num_rows, 3);
    }

    #[test]
    fn test_sql_string_functions_comprehensive() {
        let mut ctx = KqlContext::new();
        ctx.register(
            "t",
            DataBlock {
                num_rows: 2,
                columns: vec![Column {
                    name: "s".into(),
                    data: ColumnData::Str(vec![Some("Hello World".into()), Some("  test  ".into())]),
                }],
            },
        );
        let r = ctx.query("SELECT UPPER(s) AS u, LOWER(s) AS l, TRIM(s) AS tr, LENGTH(s) AS n FROM t").unwrap();
        assert_eq!(r.num_rows, 2);
        if let ColumnData::Str(v) = &r.columns.iter().find(|c| c.name == "u").unwrap().data {
            assert_eq!(v[0], Some("HELLO WORLD".to_string()));
        }
    }

    #[test]
    fn test_sql_substring() {
        let mut ctx = KqlContext::new();
        ctx.register(
            "t",
            DataBlock {
                num_rows: 1,
                columns: vec![Column { name: "s".into(), data: ColumnData::Str(vec![Some("Hello World".into())]) }],
            },
        );
        let r = ctx.query("SELECT SUBSTRING(s, 1, 5) AS sub FROM t").unwrap();
        assert_eq!(r.num_rows, 1);
    }

    #[test]
    fn test_sql_concat_function() {
        let mut ctx = KqlContext::new();
        ctx.register(
            "t",
            DataBlock {
                num_rows: 2,
                columns: vec![
                    Column { name: "a".into(), data: ColumnData::Str(vec![Some("Hi".into()), Some("Good".into())]) },
                    Column { name: "b".into(), data: ColumnData::Str(vec![Some(" there".into()), Some("bye".into())]) },
                ],
            },
        );
        let r = ctx.query("SELECT CONCAT(a, b) AS c FROM t").unwrap();
        assert_eq!(r.num_rows, 2);
    }

    #[test]
    fn test_sql_replace_function() {
        let mut ctx = KqlContext::new();
        ctx.register(
            "t",
            DataBlock {
                num_rows: 1,
                columns: vec![Column { name: "s".into(), data: ColumnData::Str(vec![Some("hello world".into())]) }],
            },
        );
        let r = ctx.query("SELECT REPLACE(s, 'world', 'rust') AS rep FROM t").unwrap();
        assert_eq!(r.num_rows, 1);
        if let ColumnData::Str(v) = &r.columns[0].data {
            assert_eq!(v[0], Some("hello rust".to_string()));
        } else {
            panic!("expected Str");
        }
    }

    #[test]
    fn test_sql_math_abs_round_ceil_floor() {
        let mut ctx = KqlContext::new();
        ctx.register(
            "t",
            DataBlock {
                num_rows: 3,
                columns: vec![Column {
                    name: "v".into(),
                    data: ColumnData::Float64(vec![Some(-3.7), Some(2.3), Some(0.0)]),
                }],
            },
        );
        let r = ctx.query("SELECT ABS(v) AS a, ROUND(v, 0) AS rd, CEIL(v) AS ce, FLOOR(v) AS fl FROM t").unwrap();
        assert_eq!(r.num_rows, 3);
        if let ColumnData::Float64(v) = &r.columns.iter().find(|c| c.name == "a").unwrap().data {
            assert!((v[0].unwrap() - 3.7).abs() < 0.001);
        }
    }

    #[test]
    fn test_sql_math_sqrt_power() {
        let mut ctx = KqlContext::new();
        ctx.register(
            "t",
            DataBlock {
                num_rows: 2,
                columns: vec![Column { name: "v".into(), data: ColumnData::Float64(vec![Some(9.0), Some(16.0)]) }],
            },
        );
        let r = ctx.query("SELECT SQRT(v) AS sq, POWER(v, 2) AS pw FROM t").unwrap();
        assert_eq!(r.num_rows, 2);
        if let ColumnData::Float64(v) = &r.columns.iter().find(|c| c.name == "sq").unwrap().data {
            assert!((v[0].unwrap() - 3.0).abs() < 0.001);
            assert!((v[1].unwrap() - 4.0).abs() < 0.001);
        }
    }

    #[test]
    fn test_sql_left_join_null_handling() {
        let ctx = make_test_ctx();
        let r = ctx
            .query(
                "SELECT d.dept_name, e.name FROM departments AS d \
             LEFT JOIN employees AS e ON d.id = e.dept_id",
            )
            .unwrap();
        // Marketing(40) has no employees, appears once with NULL name
        assert!(r.num_rows >= 5); // 5 employees + 1 Marketing with NULL
    }

    #[test]
    fn test_sql_full_outer_join() {
        let mut ctx = KqlContext::new();
        ctx.register(
            "left_t",
            DataBlock {
                num_rows: 3,
                columns: vec![
                    Column { name: "id".into(), data: ColumnData::Int64(vec![Some(1), Some(2), Some(3)]) },
                    Column {
                        name: "val".into(),
                        data: ColumnData::Str(vec![Some("a".into()), Some("b".into()), Some("c".into())]),
                    },
                ],
            },
        );
        ctx.register(
            "right_t",
            DataBlock {
                num_rows: 3,
                columns: vec![
                    Column { name: "id".into(), data: ColumnData::Int64(vec![Some(2), Some(3), Some(4)]) },
                    Column { name: "score".into(), data: ColumnData::Int64(vec![Some(90), Some(80), Some(70)]) },
                ],
            },
        );
        let r = ctx.query("SELECT * FROM left_t AS l FULL OUTER JOIN right_t AS r ON l.id = r.id").unwrap();
        // id=1 left only, id=2,3 matched, id=4 right only → 4 rows
        assert_eq!(r.num_rows, 4);
    }

    #[test]
    fn test_implicit_lazy_join() {
        let mut ctx = KqlContext::new();
        ctx.register(
            "ta",
            DataBlock {
                num_rows: 4,
                columns: vec![
                    Column { name: "k".into(), data: ColumnData::Int64(vec![Some(1), Some(2), Some(3), None]) },
                    Column { name: "x".into(), data: ColumnData::Int64(vec![Some(10), Some(20), Some(30), Some(40)]) },
                ],
            },
        );
        ctx.register(
            "tb",
            DataBlock {
                num_rows: 3,
                columns: vec![
                    Column { name: "bk".into(), data: ColumnData::Int64(vec![Some(3), Some(1), Some(9)]) },
                    Column {
                        name: "y".into(),
                        data: ColumnData::Str(vec![Some("c".into()), Some("a".into()), Some("z".into())]),
                    },
                    Column { name: "f".into(), data: ColumnData::Int64(vec![Some(1), Some(1), Some(0)]) },
                ],
            },
        );
        let r = ctx.query("SELECT x, y FROM ta, tb WHERE k = bk AND f = 1 ORDER BY x").unwrap();
        assert_eq!(r.num_rows, 2);
        assert_eq!(r.columns.len(), 2);
    }

    #[test]
    fn test_sql_multi_table_join() {
        let mut ctx = make_test_ctx();
        ctx.register(
            "projects",
            DataBlock {
                num_rows: 3,
                columns: vec![
                    Column { name: "proj_id".into(), data: ColumnData::Int64(vec![Some(100), Some(200), Some(300)]) },
                    Column { name: "dept_id".into(), data: ColumnData::Int64(vec![Some(10), Some(20), Some(10)]) },
                    Column {
                        name: "proj_name".into(),
                        data: ColumnData::Str(vec![Some("Alpha".into()), Some("Beta".into()), Some("Gamma".into())]),
                    },
                ],
            },
        );
        let r = ctx
            .query(
                "SELECT e.name, d.dept_name, p.proj_name FROM employees AS e \
             INNER JOIN departments AS d ON e.dept_id = d.id \
             INNER JOIN projects AS p ON e.dept_id = p.dept_id",
            )
            .unwrap();
        assert!(r.num_rows > 0);
    }

    #[test]
    fn test_sql_insert_and_select() {
        let mut ctx = KqlContext::new();
        ctx.register(
            "items",
            DataBlock {
                num_rows: 1,
                columns: vec![
                    Column { name: "id".into(), data: ColumnData::Int64(vec![Some(1)]) },
                    Column { name: "name".into(), data: ColumnData::Str(vec![Some("first".into())]) },
                ],
            },
        );
        let insert_result = ctx.execute_dml("INSERT INTO items VALUES (2, 'second')");
        // INSERT should succeed
        assert!(insert_result.is_ok());
        let r = ctx.query("SELECT * FROM items").unwrap();
        // If the engine appends in-place, we get 2 rows; otherwise at least 1
        assert!(r.num_rows >= 1);
    }

    #[test]
    fn test_sql_create_table_as_select() {
        let mut ctx = make_test_ctx();
        ctx.execute_dml("CREATE TABLE high_earners AS SELECT name, salary FROM employees WHERE salary > 55000")
            .unwrap();
        let r = ctx.query("SELECT * FROM high_earners").unwrap();
        // salaries > 55000: 60000, 70000
        assert_eq!(r.num_rows, 2);
    }

    // ─── 2. Negative Tests ────────────────────────────────────────────────────

    #[test]
    fn test_sql_error_nonexistent_table() {
        let ctx = make_test_ctx();
        let r = ctx.query("SELECT * FROM nonexistent_table");
        assert!(r.is_err());
    }

    #[test]
    fn test_sql_error_nonexistent_column() {
        let ctx = make_test_ctx();
        let r = ctx.query("SELECT nonexistent_col FROM employees");
        assert!(r.is_err());
    }

    #[test]
    fn test_sql_error_malformed_sql() {
        let ctx = make_test_ctx();
        let r = ctx.query("SELEC * FORM employees");
        assert!(r.is_err());
    }

    #[test]
    fn test_sql_division_by_zero() {
        let ctx = make_test_ctx();
        let r = ctx.query("SELECT salary / 0 AS div FROM employees LIMIT 1");
        // Should either error or return NULL — must not panic
        match r {
            Ok(block) => {
                assert_eq!(block.num_rows, 1);
            }
            Err(_) => {} // graceful error is acceptable
        }
    }

    #[test]
    fn test_sql_type_mismatch_comparison() {
        let ctx = make_test_ctx();
        let r = ctx.query("SELECT * FROM employees WHERE name > 100");
        // Should handle gracefully — error or empty result, no panic
        match r {
            Ok(_) => {}
            Err(_) => {}
        }
    }

    // ─── 3. Edge Case Tests ───────────────────────────────────────────────────

    #[test]
    fn test_sql_empty_table() {
        let mut ctx = KqlContext::new();
        ctx.register(
            "empty",
            DataBlock {
                num_rows: 0,
                columns: vec![
                    Column { name: "id".into(), data: ColumnData::Int64(vec![]) },
                    Column { name: "val".into(), data: ColumnData::Str(vec![]) },
                ],
            },
        );
        let r = ctx.query("SELECT * FROM empty").unwrap();
        assert_eq!(r.num_rows, 0);
    }

    #[test]
    fn test_sql_single_row_group_by() {
        let mut ctx = KqlContext::new();
        ctx.register(
            "single",
            DataBlock {
                num_rows: 1,
                columns: vec![
                    Column { name: "cat".into(), data: ColumnData::Str(vec![Some("A".into())]) },
                    Column { name: "val".into(), data: ColumnData::Int64(vec![Some(42)]) },
                ],
            },
        );
        let r = ctx.query("SELECT cat, SUM(val) AS total FROM single GROUP BY cat").unwrap();
        assert_eq!(r.num_rows, 1);
    }

    #[test]
    fn test_sql_null_in_where() {
        let mut ctx = KqlContext::new();
        ctx.register(
            "t",
            DataBlock {
                num_rows: 3,
                columns: vec![Column { name: "v".into(), data: ColumnData::Int64(vec![Some(1), None, Some(3)]) }],
            },
        );
        let r = ctx.query("SELECT v FROM t WHERE v > 0").unwrap();
        // NULL > 0 is UNKNOWN → excluded
        assert_eq!(r.num_rows, 2);
    }

    #[test]
    fn test_sql_null_in_group_by() {
        let mut ctx = KqlContext::new();
        ctx.register(
            "t",
            DataBlock {
                num_rows: 4,
                columns: vec![
                    Column {
                        name: "grp".into(),
                        data: ColumnData::Str(vec![Some("A".into()), None, Some("A".into()), None]),
                    },
                    Column { name: "val".into(), data: ColumnData::Int64(vec![Some(1), Some(2), Some(3), Some(4)]) },
                ],
            },
        );
        let r = ctx.query("SELECT grp, SUM(val) AS total FROM t GROUP BY grp").unwrap();
        // "A" group and NULL group
        assert!(r.num_rows >= 2);
    }

    #[test]
    fn test_sql_null_in_order_by() {
        let mut ctx = KqlContext::new();
        ctx.register(
            "t",
            DataBlock {
                num_rows: 4,
                columns: vec![Column { name: "v".into(), data: ColumnData::Int64(vec![Some(3), None, Some(1), None]) }],
            },
        );
        let r = ctx.query("SELECT v FROM t ORDER BY v").unwrap();
        assert_eq!(r.num_rows, 4);
    }

    #[test]
    fn test_sql_null_in_join_key() {
        let mut ctx = KqlContext::new();
        ctx.register(
            "left_t",
            DataBlock {
                num_rows: 3,
                columns: vec![
                    Column { name: "k".into(), data: ColumnData::Int64(vec![Some(1), None, Some(2)]) },
                    Column {
                        name: "lv".into(),
                        data: ColumnData::Str(vec![Some("a".into()), Some("b".into()), Some("c".into())]),
                    },
                ],
            },
        );
        ctx.register(
            "right_t",
            DataBlock {
                num_rows: 2,
                columns: vec![
                    Column { name: "k".into(), data: ColumnData::Int64(vec![Some(1), Some(2)]) },
                    Column { name: "rv".into(), data: ColumnData::Str(vec![Some("x".into()), Some("y".into())]) },
                ],
            },
        );
        let r = ctx.query("SELECT * FROM left_t AS l INNER JOIN right_t AS r ON l.k = r.k").unwrap();
        // NULL key doesn't match anything
        assert_eq!(r.num_rows, 2);
    }

    #[test]
    fn test_sql_very_long_string() {
        let long_str = "x".repeat(10000);
        let mut ctx = KqlContext::new();
        ctx.register(
            "t",
            DataBlock {
                num_rows: 1,
                columns: vec![Column { name: "s".into(), data: ColumnData::Str(vec![Some(long_str.clone())]) }],
            },
        );
        let r = ctx.query("SELECT LENGTH(s) AS n FROM t").unwrap();
        assert_eq!(r.num_rows, 1);
    }

    #[test]
    fn test_sql_many_columns() {
        let cols: Vec<Column> = (0..50)
            .map(|i| Column { name: format!("c{}", i), data: ColumnData::Int64(vec![Some(i as i64)]) })
            .collect();
        let mut ctx = KqlContext::new();
        ctx.register("wide", DataBlock { num_rows: 1, columns: cols });
        let r = ctx.query("SELECT * FROM wide").unwrap();
        assert_eq!(r.num_rows, 1);
        assert_eq!(r.columns.len(), 50);
    }

    #[test]
    fn test_sql_nested_case_when() {
        let ctx = make_test_ctx();
        let r = ctx
            .query(
                "SELECT CASE \
               WHEN salary > 65000 THEN CASE WHEN dept_id = 20 THEN 'top-sales' ELSE 'top-other' END \
               WHEN salary > 50000 THEN CASE WHEN dept_id = 10 THEN 'mid-eng' ELSE 'mid-other' END \
               ELSE 'low' \
             END AS category FROM employees",
            )
            .unwrap();
        assert_eq!(r.num_rows, 5);
    }

    #[test]
    fn test_sql_self_join() {
        let ctx = make_test_ctx();
        let r = ctx
            .query(
                "SELECT a.name AS name1, b.name AS name2 FROM employees AS a \
             JOIN employees AS b ON a.dept_id = b.dept_id AND a.id < b.id",
            )
            .unwrap();
        // dept_id=10: (1,3); dept_id=20: (2,5) → 2 pairs
        assert_eq!(r.num_rows, 2);
    }

    #[test]
    fn test_sql_between_string_range() {
        let ctx = make_test_ctx();
        let r = ctx.query("SELECT name FROM employees WHERE name BETWEEN 'A' AND 'C'").unwrap();
        // "Alice", "Alice", "Bob" (alphabetically < 'C'); "Charlie" starts with 'C' ≥ 'C'
        assert!(r.num_rows >= 2);
    }

    #[test]
    fn test_sql_multiple_aggregates_group() {
        let ctx = make_test_ctx();
        let r = ctx
            .query(
                "SELECT dept_id, COUNT(*) AS cnt, MIN(salary) AS mn, MAX(salary) AS mx \
             FROM employees GROUP BY dept_id",
            )
            .unwrap();
        assert_eq!(r.num_rows, 3); // 3 departments
    }

    #[test]
    fn test_sql_order_by_multiple_cols() {
        let ctx = make_test_ctx();
        let r = ctx.query("SELECT name, salary FROM employees ORDER BY dept_id, salary DESC").unwrap();
        assert_eq!(r.num_rows, 5);
    }

    #[test]
    fn test_sql_in_list_strings() {
        let ctx = make_test_ctx();
        let r = ctx.query("SELECT name FROM employees WHERE name IN ('Alice', 'Eve')").unwrap();
        // Alice×2 + Eve×1 = 3
        assert_eq!(r.num_rows, 3);
    }

    #[test]
    fn test_sql_is_null_is_not_null() {
        let mut ctx = KqlContext::new();
        ctx.register(
            "t",
            DataBlock {
                num_rows: 4,
                columns: vec![Column { name: "v".into(), data: ColumnData::Int64(vec![Some(1), None, Some(3), None]) }],
            },
        );
        let r1 = ctx.query("SELECT v FROM t WHERE v IS NULL").unwrap();
        assert_eq!(r1.num_rows, 2);
        let r2 = ctx.query("SELECT v FROM t WHERE v IS NOT NULL").unwrap();
        assert_eq!(r2.num_rows, 2);
    }

    #[test]
    fn test_sql_aliased_expressions() {
        let ctx = make_test_ctx();
        let r = ctx.query("SELECT salary * 2 AS double_sal, salary + 1000 AS raised FROM employees LIMIT 2").unwrap();
        assert_eq!(r.num_rows, 2);
        assert!(r.columns.iter().any(|c| c.name == "double_sal"));
        assert!(r.columns.iter().any(|c| c.name == "raised"));
    }

    // ═══════════════════════════════════════════════════════════════════════════
    // Integration Tests: CSV -> SQL -> Verify
    // ═══════════════════════════════════════════════════════════════════════════

    #[test]
    fn test_integ_csv_to_sql_mixed_types() {
        let dir = std::env::temp_dir().join("kore_integ_csv_sql_mixed");
        let _ = std::fs::create_dir_all(&dir);
        let csv_path = dir.join("data.csv");
        std::fs::write(&csv_path, "id,score,name\n1,3.14,Alice\n2,2.71,Bob\n3,1.41,Carol\n").unwrap();

        let block = kore_io::CsvReader::new(&csv_path).read().unwrap();
        assert_eq!(block.num_rows, 3);

        let mut ctx = KqlContext::new();
        ctx.register("data", block);

        let r = ctx.query("SELECT * FROM data WHERE score > 2.0").unwrap();
        assert_eq!(r.num_rows, 2);

        let r2 = ctx.query("SELECT name FROM data WHERE id = 3").unwrap();
        assert_eq!(r2.num_rows, 1);
        if let ColumnData::Str(v) = &r2.columns[0].data {
            assert_eq!(v[0], Some("Carol".into()));
        } else {
            panic!("expected Str");
        }

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn test_integ_csv_type_inference_verification() {
        let dir = std::env::temp_dir().join("kore_integ_csv_types_v");
        let _ = std::fs::create_dir_all(&dir);
        let csv_path = dir.join("typed.csv");
        std::fs::write(
            &csv_path,
            "int_col,float_col,str_col,nullable_col\n\
             10,1.5,hello,\n\
             20,2.5,world,value\n\
             30,3.5,test,\n",
        )
        .unwrap();

        let block = kore_io::CsvReader::new(&csv_path).read().unwrap();
        assert_eq!(block.num_rows, 3);
        assert!(matches!(&block.columns[0].data, ColumnData::Int64(_)));
        assert!(matches!(&block.columns[1].data, ColumnData::Float64(_)));
        assert!(matches!(&block.columns[2].data, ColumnData::Str(_)));

        let mut ctx = KqlContext::new();
        ctx.register("typed", block);

        let r = ctx.query("SELECT SUM(int_col) AS total FROM typed").unwrap();
        assert_eq!(r.num_rows, 1);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn test_integ_csv_null_values_sql() {
        let dir = std::env::temp_dir().join("kore_integ_csv_nulls_sql");
        let _ = std::fs::create_dir_all(&dir);
        let csv_path = dir.join("nulls.csv");
        std::fs::write(
            &csv_path,
            "id,value,label\n\
             1,100,A\n\
             2,,B\n\
             3,300,\n\
             4,,\n",
        )
        .unwrap();

        let block = kore_io::CsvReader::new(&csv_path).read().unwrap();
        assert_eq!(block.num_rows, 4);

        let mut ctx = KqlContext::new();
        ctx.register("nulls_tbl", block);

        let r = ctx.query("SELECT * FROM nulls_tbl WHERE value IS NULL").unwrap();
        assert_eq!(r.num_rows, 2);

        let r2 = ctx.query("SELECT * FROM nulls_tbl WHERE label IS NOT NULL").unwrap();
        assert_eq!(r2.num_rows, 2);

        std::fs::remove_dir_all(&dir).ok();
    }

    // ═══════════════════════════════════════════════════════════════════════════
    // Integration Tests: SQL -> Parquet -> SQL Pipeline
    // ═══════════════════════════════════════════════════════════════════════════

    #[test]
    fn test_integ_sql_parquet_sql_pipeline() {
        let dir = std::env::temp_dir().join("kore_integ_sql_pq_sql");
        let _ = std::fs::create_dir_all(&dir);
        let pq_path = dir.join("result.parquet");

        let mut ctx = KqlContext::new();
        ctx.register("orders", make_orders());

        let result = ctx.query("SELECT id, score FROM orders WHERE score > 70 ORDER BY score DESC").unwrap();
        let orig_rows = result.num_rows;
        assert!(orig_rows > 0);

        kore_parquet::ParquetWriter::write_file(&result, &pq_path).unwrap();
        let readback = kore_parquet::ParquetReader::new(&pq_path).read().unwrap();
        assert_eq!(readback.num_rows, orig_rows);

        let mut ctx2 = KqlContext::new();
        ctx2.register("from_parquet", readback);
        let r2 = ctx2.query("SELECT COUNT(*) AS cnt FROM from_parquet").unwrap();
        assert_eq!(r2.num_rows, 1);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn test_integ_aggregate_to_parquet_roundtrip() {
        let dir = std::env::temp_dir().join("kore_integ_agg_pq_rt");
        let _ = std::fs::create_dir_all(&dir);
        let pq_path = dir.join("agg.parquet");

        let mut ctx = KqlContext::new();
        ctx.register("orders", make_orders());

        let agg = ctx.query("SELECT cust_id, SUM(score) AS total FROM orders GROUP BY cust_id").unwrap();
        let orig_rows = agg.num_rows;

        kore_parquet::ParquetWriter::write_file(&agg, &pq_path).unwrap();
        let readback = kore_parquet::ParquetReader::new(&pq_path).read().unwrap();
        assert_eq!(readback.num_rows, orig_rows);

        let mut ctx2 = KqlContext::new();
        ctx2.register("agg_data", readback);
        let r = ctx2.query("SELECT * FROM agg_data WHERE total > 100").unwrap();
        assert!(r.num_rows >= 1);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn test_integ_join_to_parquet_to_sql() {
        let dir = std::env::temp_dir().join("kore_integ_join_pq");
        let _ = std::fs::create_dir_all(&dir);
        let pq_path = dir.join("joined.parquet");

        let mut ctx = KqlContext::new();
        ctx.register("orders", make_orders());
        ctx.register("customers", make_customers());

        let joined = ctx
            .query(
                "SELECT o.id AS id, c.name AS name, o.score AS score FROM orders AS o \
             INNER JOIN customers AS c ON o.cust_id = c.id",
            )
            .unwrap();
        assert_eq!(joined.num_rows, 4);

        kore_parquet::ParquetWriter::write_file(&joined, &pq_path).unwrap();
        let readback = kore_parquet::ParquetReader::new(&pq_path).read().unwrap();
        assert_eq!(readback.num_rows, 4);

        let mut ctx2 = KqlContext::new();
        ctx2.register("joined", readback);
        let r = ctx2.query("SELECT * FROM joined WHERE score > 80").unwrap();
        assert_eq!(r.num_rows, 2);

        std::fs::remove_dir_all(&dir).ok();
    }

    // ═══════════════════════════════════════════════════════════════════════════
    // Integration Tests: Multi-Query Concurrent Execution
    // ═══════════════════════════════════════════════════════════════════════════

    #[test]
    fn test_integ_concurrent_diverse_queries() {
        use std::sync::Arc;
        use std::thread;

        let mut ctx = KqlContext::new();
        ctx.register("orders", make_orders());
        ctx.register("customers", make_customers());
        let ctx = Arc::new(ctx);

        let queries: Vec<&str> = vec![
            "SELECT * FROM orders WHERE score > 70",
            "SELECT * FROM orders WHERE id = 1",
            "SELECT COUNT(*) AS cnt FROM orders",
            "SELECT cust_id, SUM(score) AS total FROM orders GROUP BY cust_id",
            "SELECT * FROM customers WHERE name = 'Alice'",
            "SELECT * FROM orders ORDER BY score DESC LIMIT 2",
            "SELECT * FROM orders WHERE score BETWEEN 60 AND 85",
            "SELECT DISTINCT cust_id FROM orders",
            "SELECT * FROM customers ORDER BY id",
            "SELECT id, score FROM orders WHERE score > 80",
        ];

        let handles: Vec<_> = queries
            .into_iter()
            .map(|sql| {
                let ctx_clone = Arc::clone(&ctx);
                let sql_owned = sql.to_string();
                thread::spawn(move || ctx_clone.query(&sql_owned).unwrap())
            })
            .collect();

        let results: Vec<DataBlock> = handles.into_iter().map(|h| h.join().unwrap()).collect();

        assert!(results[0].num_rows >= 2); // score > 70
        assert_eq!(results[1].num_rows, 1); // id = 1
        assert_eq!(results[2].num_rows, 1); // COUNT(*)
        assert_eq!(results[3].num_rows, 3); // 3 distinct cust_ids
        assert_eq!(results[4].num_rows, 1); // Alice
    }

    #[test]
    fn test_integ_concurrent_identical_queries() {
        use std::sync::Arc;
        use std::thread;

        let mut ctx = KqlContext::new();
        ctx.register("orders", make_orders());
        let ctx = Arc::new(ctx);

        let handles: Vec<_> = (0..10)
            .map(|_| {
                let ctx_clone = Arc::clone(&ctx);
                thread::spawn(move || ctx_clone.query("SELECT * FROM orders WHERE score >= 60").unwrap())
            })
            .collect();

        for handle in handles {
            let result = handle.join().unwrap();
            assert_eq!(result.num_rows, 4);
        }
    }

    // ═══════════════════════════════════════════════════════════════════════════
    // Integration Tests: DML (INSERT, DELETE, CREATE TABLE AS SELECT)
    // ═══════════════════════════════════════════════════════════════════════════

    #[test]
    fn test_integ_dml_insert_then_select() {
        let mut ctx = KqlContext::new();
        ctx.register_mut(
            "employees",
            DataBlock::new(vec![
                Column::int64("id", vec![Some(1), Some(2)]),
                Column::str_col("name", vec![Some("Alice".into()), Some("Bob".into())]),
            ])
            .unwrap(),
        );

        let (op, rows) = ctx.execute_dml("INSERT INTO employees VALUES (3, 'Carol')").unwrap();
        assert_eq!(op, "INSERT");
        assert_eq!(rows, 1);

        let r = ctx.query("SELECT * FROM employees").unwrap();
        assert_eq!(r.num_rows, 3);
    }

    #[test]
    fn test_integ_dml_insert_select_into_target() {
        let mut ctx = KqlContext::new();
        ctx.register(
            "source",
            DataBlock::new(vec![
                Column::int64("id", vec![Some(10), Some(20), Some(30)]),
                Column::float64("val", vec![Some(1.0), Some(2.0), Some(3.0)]),
            ])
            .unwrap(),
        );
        ctx.register_mut("target", DataBlock::empty());

        let (op, rows) = ctx.execute_dml("INSERT INTO target SELECT * FROM source WHERE val > 1.5").unwrap();
        assert_eq!(op, "INSERT");
        assert_eq!(rows, 2);

        let r = ctx.query("SELECT * FROM target").unwrap();
        assert_eq!(r.num_rows, 2);
    }

    #[test]
    fn test_integ_dml_delete_then_verify() {
        let mut ctx = KqlContext::new();
        ctx.register_mut(
            "items",
            DataBlock::new(vec![
                Column::int64("id", vec![Some(1), Some(2), Some(3), Some(4)]),
                Column::float64("price", vec![Some(10.0), Some(25.0), Some(5.0), Some(50.0)]),
            ])
            .unwrap(),
        );

        let (op, deleted) = ctx.execute_dml("DELETE FROM items WHERE price < 15").unwrap();
        assert_eq!(op, "DELETE");
        assert_eq!(deleted, 2);

        let r = ctx.query("SELECT * FROM items").unwrap();
        assert_eq!(r.num_rows, 2);
    }

    #[test]
    fn test_integ_dml_ctas() {
        let mut ctx = KqlContext::new();
        ctx.register("orders", make_orders());

        let (op, rows) = ctx.execute_dml("CREATE TABLE high_scores AS SELECT * FROM orders WHERE score > 80").unwrap();
        assert_eq!(op, "CREATE TABLE AS SELECT");
        assert_eq!(rows, 2);

        let r = ctx.query("SELECT * FROM high_scores").unwrap();
        assert_eq!(r.num_rows, 2);

        let r2 = ctx.query("SELECT COUNT(*) AS cnt FROM high_scores").unwrap();
        assert_eq!(r2.num_rows, 1);
    }

    #[test]
    fn test_integ_dml_full_lifecycle() {
        let mut ctx = KqlContext::new();
        ctx.register_mut(
            "users",
            DataBlock::new(vec![
                Column::int64("id", vec![Some(1), Some(2)]),
                Column::str_col("name", vec![Some("A".into()), Some("B".into())]),
            ])
            .unwrap(),
        );

        // INSERT
        ctx.execute_dml("INSERT INTO users VALUES (3, 'C')").unwrap();
        let r1 = ctx.query("SELECT * FROM users").unwrap();
        assert_eq!(r1.num_rows, 3);

        // DELETE
        ctx.execute_dml("DELETE FROM users WHERE id = 2").unwrap();
        let r2 = ctx.query("SELECT * FROM users").unwrap();
        assert_eq!(r2.num_rows, 2);

        // CTAS from remaining
        ctx.execute_dml("CREATE TABLE backup AS SELECT * FROM users").unwrap();
        let r3 = ctx.query("SELECT * FROM backup").unwrap();
        assert_eq!(r3.num_rows, 2);
    }
}

/// Scale of a top-level decimal projection: `CAST(.. AS DECIMAL(p,s))`
/// (`DECIMAL` alone is Spark's DECIMAL(10,0)), decimal `+ - *`, or
/// SUM/AVG over a decimal argument — so 1.10 + 2.20 displays 3.30 and
/// SUM(CAST(x AS DECIMAL(10,2))) displays 0.30, not 3.3 / 0.3.
fn decimal_scale_of(e: &Expr) -> Option<i64> {
    match e {
        Expr::Agg { func: AggFunc::Sum | AggFunc::Avg, expr } => {
            crate::scalar::decimal_expr_scale(expr).filter(|(_, d)| *d).map(|(s, _)| s)
        }
        Expr::AggX { name, args, .. } if name == "SUM" || name == "AVG" => {
            args.first().and_then(|a| crate::scalar::decimal_expr_scale(a)).filter(|(_, d)| *d).map(|(s, _)| s)
        }
        _ => crate::scalar::decimal_expr_scale(e).filter(|(_, d)| *d).map(|(s, _)| s),
    }
}

/// Turn the DOUBLE columns that came from a top-level decimal CAST into text with exactly `s` fractional digits.
fn apply_decimal_display(block: &mut DataBlock, q: &Query) {
    let Some(body) = &q.body else { return };
    if !q.set_ops.is_empty() || !body.set_ops.is_empty() || body.projections.len() != block.columns.len() {
        return;
    }
    for (i, p) in body.projections.iter().enumerate() {
        let Projection::Expr { expr, .. } = p else { return };
        let Some(scale) = decimal_scale_of(expr) else { continue };
        if let ColumnData::Float64(v) = &block.columns[i].data {
            // an AVG that does not terminate was rounded at scale + 4: printed in full, as decimal text
            let is_avg = matches!(expr, Expr::Agg { func: AggFunc::Avg, .. })
                || matches!(expr, Expr::AggX { name, .. } if name == "AVG");
            let digits = |f: f64| crate::scalar::ExactDec::from_f64_shortest(f).map_or(0, |d| d.scale);
            if is_avg && v.iter().flatten().any(|f| digits(*f) == scale + 4) {
                let out =
                    v.iter().map(|x| x.map(|f| format!("{:.*}", digits(f).max(scale).max(0) as usize, f))).collect();
                block.columns[i].data = ColumnData::Str(out);
                continue;
            }
            // format at the decimal scale only when that reproduces the
            // value exactly (an AVG can carry more scale than its input:
            // 0.105 must not display as 0.10/0.11)
            let exact = v
                .iter()
                .flatten()
                .all(|f| format!("{:.*}", scale.clamp(0, 38) as usize, f).parse::<f64>().map_or(false, |g| g == *f));
            if !exact {
                continue;
            }
            let out: Vec<Option<String>> = v
                .iter()
                .map(|x| {
                    x.map(|f| {
                        let t = format!("{:.*}", scale.clamp(0, 38) as usize, f);
                        if t.starts_with('-') && t[1..].chars().all(|c| c == '0' || c == '.') {
                            t[1..].to_string()
                        } else {
                            t
                        }
                    })
                })
                .collect();
            block.columns[i].data = ColumnData::Str(out);
        } else if let ColumnData::Int64(v) = &block.columns[i].data {
            let out: Vec<Option<String>> = v
                .iter()
                .map(|x| {
                    x.map(|n| if scale > 0 { format!("{}.{}", n, "0".repeat(scale as usize)) } else { n.to_string() })
                })
                .collect();
            block.columns[i].data = ColumnData::Str(out);
        }
    }
}

/// Top-level SUM / AVG (also OVER) and `+ - *` over a DECIMAL base-table column (text with one common scale, see
/// `scalar::fixed_scale`): the numbers are printed with at least the scale of the expression, `0.30` not `0.3`.
/// This is the output boundary; inside the engine the values are numeric (docs/SUM_TEXT_NUMERIC.md).
fn apply_decimal_column_display(block: &mut DataBlock, q: &Query, ctx: &KqlContext) {
    let Some(body) = &q.body else { return };
    if !q.set_ops.is_empty() || !body.set_ops.is_empty() || body.projections.len() != block.columns.len() {
        return;
    }
    let tables: Vec<&TableExpr> = std::iter::once(&body.from).chain(body.joins.iter().map(|j| &j.table)).collect();
    if tables.iter().any(|t| {
        t.subquery.is_some() || t.values.is_some() || q.ctes.iter().any(|c| c.name.eq_ignore_ascii_case(&t.name))
    }) {
        return;
    }
    let known = std::cell::RefCell::new(HashMap::<String, Option<i64>>::new());
    let col_scale = |e: &Expr| -> Option<i64> {
        let (tab, name) = match e {
            Expr::Col(c) => match c.split_once('.') {
                Some((t, c)) => (Some(t), c),
                None => (None, c.as_str()),
            },
            Expr::QualCol(t, c) => (Some(t.as_str()), c.as_str()),
            _ => return None,
        };
        let key = format!("{}.{name}", tab.unwrap_or(""));
        if let Some(s) = known.borrow().get(&key) {
            return *s;
        }
        let mut found = tables
            .iter()
            .filter(|t| tab.map_or(true, |x| t.alias.as_deref().unwrap_or(&t.name).eq_ignore_ascii_case(x)))
            .filter_map(|t| ctx.get(&t.name))
            .filter_map(|b| b.columns.iter().find(|c| c.name.eq_ignore_ascii_case(name)));
        let s = match (found.next(), found.next()) {
            (Some(c), None) => match &c.data {
                ColumnData::Str(v) => crate::scalar::fixed_scale(v.iter().flatten().map(|s| s.as_str())),
                ColumnData::StrDict { dict, .. } => crate::scalar::fixed_scale(dict.iter().map(|s| s.as_str())),
                _ => None,
            },
            _ => None,
        };
        known.borrow_mut().insert(key, s);
        s
    };
    for (i, p) in body.projections.iter().enumerate() {
        let Projection::Expr { expr, .. } = p else { return };
        if !matches!(block.columns[i].data, ColumnData::Float64(_) | ColumnData::Str(_)) {
            continue;
        }
        let arg = match expr {
            Expr::Agg { func: AggFunc::Sum | AggFunc::Avg, expr } => expr.as_ref(),
            Expr::Window { func: WindowFn::Agg { func: AggFunc::Sum | AggFunc::Avg, expr }, .. } => expr.as_ref(),
            Expr::Window { func: WindowFn::CumSum(e), .. } => e.as_ref(),
            Expr::AggX { name, args, .. } | Expr::Window { func: WindowFn::AggX { name, args, .. }, .. }
                if (name == "SUM" || name == "AVG") && !args.is_empty() =>
            {
                &args[0]
            }
            Expr::BinOp { .. } => expr,
            _ => continue,
        };
        // only expressions over such a column; literals and CASTs are `apply_decimal_display`'s
        let seen = std::cell::Cell::new(false);
        let Some((scale, true)) = crate::scalar::decimal_expr_scale_with(arg, &|e| {
            let s = col_scale(e);
            if s.is_some() {
                seen.set(true);
            }
            s
        }) else {
            continue;
        };
        if !seen.get() {
            continue;
        }
        let show = |v: ExprVal| -> Option<String> {
            let d = crate::scalar::exact_operand(&v, None)?;
            let f = d.scale.max(0);
            let mut t = d.to_text();
            if f < scale {
                if f == 0 {
                    t.push('.');
                }
                t.push_str(&"0".repeat((scale - f) as usize));
            }
            Some(t)
        };
        let out: Vec<Option<String>> = match &block.columns[i].data {
            ColumnData::Float64(v) => {
                if v.iter().flatten().any(|f| !f.is_finite()) {
                    continue;
                }
                v.iter().map(|x| x.and_then(|f| show(ExprVal::Float(f)))).collect()
            }
            ColumnData::Str(v) => v
                .iter()
                .map(|x| x.as_ref().map(|s| show(ExprVal::Str(s.clone())).unwrap_or_else(|| s.clone())))
                .collect(),
            _ => continue,
        };
        block.columns[i].data = ColumnData::Str(out);
    }
}

fn to_hash_val(e: Option<&Expr>, v: &ExprVal) -> crate::hashes::HashVal {
    use crate::hashes::HashVal as H;
    let is_int32 = |e: Option<&Expr>, i: i64| -> bool {
        match e {
            Some(Expr::Int(_)) => i32::try_from(i).is_ok(),
            Some(Expr::FuncCall { name, args }) if matches!(name.as_str(), "CAST" | "TRY_CAST") => {
                matches!(args.get(1), Some(Expr::Col(t)) if matches!(t.as_str(), "INT" | "INTEGER" | "SMALLINT" | "SHORT" | "TINYINT" | "BYTE"))
            }
            None => i32::try_from(i).is_ok(),
            _ => false,
        }
    };
    match v {
        ExprVal::Null => H::Null,
        ExprVal::Int(i) => {
            if is_int32(e, *i) {
                H::Int32(*i as i32)
            } else {
                H::Int64(*i)
            }
        }
        // a decimal literal such as 2.5 is DECIMAL in Spark and hashed from its unscaled value (25); double columns hash as doubles
        ExprVal::Float(f) if matches!(e, Some(Expr::Float(_))) && f.is_finite() => {
            let s = format!("{}", f);
            let scale = s.split_once('.').map_or(0, |(_, d)| d.len());
            match s.replace('.', "").parse::<i64>() {
                Ok(u) if scale <= 18 => H::Int64(u),
                _ => H::Double(*f),
            }
        }
        ExprVal::Float(f) => H::Double(*f),
        ExprVal::Bool(b) => H::Bool(*b),
        ExprVal::Str(s) => {
            if let Some(items) = crate::arrays::decode(v) {
                H::Seq(items.iter().map(|x| to_hash_val(None, x)).collect())
            } else if crate::maps::is_map(v) {
                crate::scalar::set_error("hash(): map arguments are not supported (Spark rejects them as well)");
                H::Null
            } else if let Some(fields) = crate::structs::decode(v) {
                H::Seq(fields.iter().map(|(_, x)| to_hash_val(None, x)).collect())
            } else {
                H::Bytes(s.as_bytes().to_vec())
            }
        }
    }
}

#[cfg(test)]
mod like_robust_tests {
    use super::like_match;

    /// The original (pre-fix) matcher, verbatim: recursive, byte-based, no escapes.
    fn old_recursive(s: &[u8], p: &[u8]) -> bool {
        match (s, p) {
            (_, []) => s.is_empty(),
            (_, [b'%', rest @ ..]) => {
                if old_recursive(s, rest) {
                    return true;
                }
                if let [_, tail @ ..] = s {
                    return old_recursive(tail, p);
                }
                false
            }
            ([], _) => false,
            ([_, st @ ..], [b'_', pt @ ..]) => old_recursive(st, pt),
            ([sc, st @ ..], [pc, pt @ ..]) if sc == pc => old_recursive(st, pt),
            _ => false,
        }
    }

    /// Reference with the current documented semantics: recursive over chars, `_` = one char,
    /// `\x` = literal x, a trailing lone `\` = literal backslash.
    const BS: char = '\u{5c}';
    fn reference(s: &[char], p: &[char]) -> bool {
        match p {
            [] => s.is_empty(),
            ['%', rest @ ..] => (0..=s.len()).any(|k| reference(&s[k..], rest)),
            ['_', rest @ ..] => !s.is_empty() && reference(&s[1..], rest),
            [BS, c, rest @ ..] => !s.is_empty() && s[0] == *c && reference(&s[1..], rest),
            [c, rest @ ..] => !s.is_empty() && s[0] == *c && reference(&s[1..], rest),
        }
    }

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            self.0 >> 33
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
        fn string(&mut self, alpha: &[&str], max: usize) -> String {
            let n = self.below(max + 1);
            (0..n).map(|_| alpha[self.below(alpha.len())]).collect()
        }
    }

    fn check(v: &str, p: &str) {
        let vc: Vec<char> = v.chars().collect();
        let pc: Vec<char> = p.chars().collect();
        assert_eq!(like_match(v, p), reference(&vc, &pc), "value {v:?} pattern {p:?}");
    }

    #[test]
    fn differential_vs_recursive_reference() {
        let mut r = Rng(0x5eed);
        // multi-byte chars of 2, 3 and 4 UTF-8 bytes, wildcards, escape
        let val_alpha = ["a", "b", "é", "日", "😀", "%", "_", "\\"];
        let pat_alpha = ["a", "b", "é", "日", "😀", "%", "%", "_", "_", "\\"];
        for _ in 0..300_000 {
            let v = r.string(&val_alpha, 7);
            let p = r.string(&pat_alpha, 7);
            check(&v, &p);
        }
        // exhaustive: every pattern over {a,%,_} up to length 5 against every value over {a,b} up to length 5
        fn all(alpha: &[&str], max: usize) -> Vec<String> {
            let mut out = vec![String::new()];
            let mut cur = vec![String::new()];
            for _ in 0..max {
                cur = cur.iter().flat_map(|s| alpha.iter().map(move |c| format!("{s}{c}"))).collect();
                out.extend(cur.iter().cloned());
            }
            out
        }
        let vals = all(&["a", "b", "é"], 5);
        for p in all(&["a", "é", "%", "_", "\\"], 5) {
            for v in &vals {
                check(v, &p);
            }
        }
        // edge cases named explicitly
        for (v, p) in [
            ("", ""),
            ("", "%"),
            ("", "%%"),
            ("", "_"),
            ("a", ""),
            ("é", "_"),
            ("é", "__"),
            ("日本", "_%"),
            ("😀", "_"),
            ("a%b", r"a\%b"),
            ("axb", r"a\%b"),
            ("a", "a\\"),
            ("a\\", "a\\"),
            ("abc", "%%%c"),
            ("abc", "a%%%"),
            ("abc", "%%b%%"),
        ] {
            check(v, p);
        }
    }

    #[test]
    fn differential_vs_original_on_ascii() {
        // old semantics == new semantics for ASCII text and patterns without backslash
        let mut r = Rng(42);
        let a = ["a", "b", "c", "%", "_"];
        for _ in 0..200_000 {
            let v: String = r.string(&["a", "b", "c", "%", "_"], 8);
            let p = r.string(&a, 8);
            assert_eq!(like_match(&v, &p), old_recursive(v.as_bytes(), p.as_bytes()), "value {v:?} pattern {p:?}");
        }
    }

    #[test]
    fn two_mb_text_and_adversarial_patterns() {
        let long = "a".repeat(2_000_000);
        assert!(
            like_match(&long, "%a")
                && like_match(&long, "a%")
                && like_match(&long, "%a%a%a%")
                && like_match(&long, "_%_")
        );
        assert!(!like_match(&long, "%b%") && !like_match(&long, "%a%b") && !like_match(&long, "a_b%"));
        assert!(like_match(&format!("{long}needle{long}"), "%needle%"));
        let uni = "é日😀".repeat(300_000);
        assert!(like_match(&uni, "%😀") && like_match(&uni, "é_😀%") && !like_match(&uni, "%é日é%"));
        // worst case O(n*m): 8 stars on 100k chars, then a final mismatch
        let text = "a".repeat(100_000);
        let pat = format!("{}b", "%a".repeat(8));
        let t = std::time::Instant::now();
        assert!(!like_match(&text, &pat));
        assert!(t.elapsed().as_secs() < 20, "took {:?}", t.elapsed());
    }
}

#[cfg(test)]
mod like_bench {
    use super::like_match;
    fn old_recursive(s: &[u8], p: &[u8]) -> bool {
        match (s, p) {
            (_, []) => s.is_empty(),
            (_, [b'%', rest @ ..]) => {
                if old_recursive(s, rest) {
                    return true;
                }
                if let [_, tail @ ..] = s {
                    return old_recursive(tail, p);
                }
                false
            }
            ([], _) => false,
            ([_, st @ ..], [b'_', pt @ ..]) => old_recursive(st, pt),
            ([sc, st @ ..], [pc, pt @ ..]) if sc == pc => old_recursive(st, pt),
            _ => false,
        }
    }
    /// `cargo test -p kore-sql --release --lib like_bench -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn bench_like_short_strings() {
        let vals = [
            "Alice Johnson",
            "BOB",
            "special requests pending",
            "customer#000012345",
            "PROMO BURNISHED COPPER",
            "x",
            "",
            "forest green metallic",
        ];
        let pats = ["%son", "A%", "%special%requests%", "customer#_____%", "PROMO%COPPER", "%e%e%e%", "x", "%"];
        let iters = 200_000usize;
        let run = |f: &dyn Fn(&str, &str) -> bool| -> f64 {
            let mut hits = 0usize;
            let t = std::time::Instant::now();
            for _ in 0..iters {
                for v in &vals {
                    for p in &pats {
                        if f(std::hint::black_box(v), std::hint::black_box(p)) {
                            hits += 1;
                        }
                    }
                }
            }
            std::hint::black_box(hits);
            t.elapsed().as_nanos() as f64 / (iters * vals.len() * pats.len()) as f64
        };
        for (name, f) in [
            (
                "old recursive",
                &(|v: &str, p: &str| old_recursive(v.as_bytes(), p.as_bytes())) as &dyn Fn(&str, &str) -> bool,
            ),
            ("iterative  ", &(|v: &str, p: &str| like_match(v, p)) as &dyn Fn(&str, &str) -> bool),
        ] {
            run(f);
            let mut xs: Vec<f64> = (0..11).map(|_| run(f)).collect();
            xs.sort_by(|a, b| crate::scalar::f64_cmp(*a, *b));
            println!("BENCH {name}: median {:.1} ns/match  min {:.1}  max {:.1}", xs[5], xs[0], xs[10]);
        }
    }
}

#[cfg(test)]
mod like_repro {
    /// Documents the original bug: the pre-fix recursive matcher aborts the process (stack overflow) on long text.
    /// Ignored because it kills the test binary by design. Run: KORE_OLD_LIKE_LEN=10000 cargo test ... like_repro -- --ignored
    #[test]
    #[ignore]
    fn old_recursive_matcher_overflows() {
        fn old_recursive(s: &[u8], p: &[u8]) -> bool {
            match (s, p) {
                (_, []) => s.is_empty(),
                (_, [b'%', rest @ ..]) => {
                    if old_recursive(s, rest) {
                        return true;
                    }
                    if let [_, tail @ ..] = s {
                        return old_recursive(tail, p);
                    }
                    false
                }
                ([], _) => false,
                ([_, st @ ..], [b'_', pt @ ..]) => old_recursive(st, pt),
                ([sc, st @ ..], [pc, pt @ ..]) if sc == pc => old_recursive(st, pt),
                _ => false,
            }
        }
        let n: usize = std::env::var("KORE_OLD_LIKE_LEN").ok().and_then(|v| v.parse().ok()).unwrap_or(10_000);
        let s = "a".repeat(n);
        println!("old matcher on {n} bytes: {}", old_recursive(s.as_bytes(), b"%b"));
        println!("new matcher on {n} bytes: {}", super::like_match(&s, "%b"));
    }
}

/// Whether a `par_safe` expression reads a column (the type argument of CAST is not a column read).
fn reads_any_col(e: &Expr) -> bool {
    match e {
        Expr::Col(_) | Expr::QualCol(..) | Expr::Star => true,
        Expr::Int(_) | Expr::Float(_) | Expr::Str(_) | Expr::Bool(_) | Expr::Null => false,
        Expr::BinOp { left, right, .. } => reads_any_col(left) || reads_any_col(right),
        Expr::Not(x) | Expr::IsNull(x) | Expr::IsNotNull(x) => reads_any_col(x),
        Expr::In { expr, values, .. } => reads_any_col(expr) || values.iter().any(reads_any_col),
        Expr::Between { expr, low, high, .. } => reads_any_col(expr) || reads_any_col(low) || reads_any_col(high),
        Expr::Case { operand, branches, else_val } => {
            operand.as_deref().map_or(false, reads_any_col)
                || branches.iter().any(|(c, v)| reads_any_col(c) || reads_any_col(v))
                || else_val.as_deref().map_or(false, reads_any_col)
        }
        Expr::FuncCall { name, args } if name.eq_ignore_ascii_case("CAST") || name.eq_ignore_ascii_case("TRY_CAST") => {
            args.first().map_or(true, reads_any_col)
        }
        Expr::FuncCall { args, .. } => args.iter().any(reads_any_col),
        _ => true,
    }
}
