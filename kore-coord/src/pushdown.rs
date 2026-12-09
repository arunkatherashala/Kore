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
//!   CTEs, joins or set operations, for WHERE conjuncts `int_col op int_literal`
//!   (op one of `= < <= > >=`) on plain signed INT32/INT64 columns, and only
//!   when the min/max statistics prove that no row of the group can match.
//!   If every group would be skipped, the smallest one is still read so the
//!   engine sees a table of the same shape.

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};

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
}

impl LazyParquetTable {
    /// Fetch the footer of `key` (2 range requests) and keep it.
    pub fn open(store: Arc<dyn ObjectStore>, key: &str) -> Result<Self, KoreError> {
        let err = |m: String| KoreError::InvalidArgument(format!("parquet footer {key}: {m}"));
        let file_len = store.object_size(key)?;
        if file_len < 12 { return Err(err("object too small to be Parquet".into())); }
        let tail = store.get_range(key, file_len - 8, 8)?;
        if tail.len() != 8 || &tail[4..8] != b"PAR1" { return Err(err("missing PAR1 footer magic".into())); }
        let meta_len = u32::from_le_bytes([tail[0], tail[1], tail[2], tail[3]]) as u64;
        if meta_len + 8 > file_len { return Err(err("footer length exceeds object size".into())); }
        let meta_bytes = store.get_range(key, file_len - 8 - meta_len, meta_len as usize)?;
        let meta = ParquetMetaDataReader::decode_metadata(&meta_bytes).map_err(|e| err(e.to_string()))?;
        let columns = meta.file_metadata().schema_descr().root_schema().get_fields()
            .iter().map(|f| f.name().to_string()).collect();
        Ok(Self { store, key: key.to_string(), file_len, tail, meta_bytes, meta: Arc::new(meta), columns })
    }

    /// Top-level column names in file order.
    pub fn columns(&self) -> &[String] { &self.columns }

    /// Bytes of the cached footer (tail + metadata).
    pub fn footer_len(&self) -> u64 { (self.tail.len() + self.meta_bytes.len()) as u64 }

    pub fn metadata(&self) -> &ParquetMetaData { &self.meta }

    /// Read `columns` (`None` = all) of `row_groups` (`None` = all). The footer
    /// is served from the cache, so the store sees only column-chunk ranges.
    /// Returns the block and the bytes fetched from the store.
    pub fn read(&self, columns: Option<&[String]>, row_groups: Option<&[usize]>) -> Result<(DataBlock, u64), KoreError> {
        let meta_start = self.file_len - self.footer_len();
        let mut fetched = 0u64;
        let names: Option<Vec<&str>> = columns.map(|c| c.iter().map(|s| s.as_str()).collect());
        let (block, _st) = kore_parquet::read_ranged(
            self.file_len,
            |start, len| {
                if start == self.file_len - 8 && len == 8 { return Ok(self.tail.clone()); }
                if start == meta_start && len == self.meta_bytes.len() { return Ok(self.meta_bytes.clone()); }
                fetched += len as u64;
                self.store.get_range(&self.key, start, len).map_err(|e| e.to_string())
            },
            names.as_deref(),
            row_groups,
        ).map_err(|e| KoreError::InvalidArgument(format!("parquet range read {}: {e}", self.key)))?;
        Ok((block, fetched))
    }

    /// Index of the column whose chunks are smallest (used when a query names
    /// no column at all, e.g. `SELECT COUNT(*) FROM t`).
    fn cheapest_column(&self) -> usize {
        let sd = self.meta.file_metadata().schema_descr();
        let mut size = vec![0i64; self.columns.len()];
        for rg in self.meta.row_groups() {
            for leaf in 0..sd.num_columns() {
                size[sd.get_column_root_idx(leaf)] += rg.column(leaf).compressed_size();
            }
        }
        (0..size.len()).min_by_key(|&i| size[i]).unwrap_or(0)
    }

    fn row_group_bytes(&self, rg: usize) -> i64 { self.meta.row_group(rg).compressed_size() }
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
    fn default() -> Self { Self::new() }
}

impl PushdownContext {
    pub fn new() -> Self { Self::with_base(KqlContext::new()) }

    pub fn with_base(base: KqlContext) -> Self {
        Self { base, lazy: BTreeMap::new(), last: Mutex::new(PushdownReport::default()) }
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

    pub fn lazy_table(&self, name: &str) -> Option<&LazyParquetTable> { self.lazy.get(name) }

    /// Report of the last `query` call.
    pub fn last_report(&self) -> PushdownReport { self.last.lock().map(|r| r.clone()).unwrap_or_default() }

    /// Run `sql`, fetching only the columns (and row groups) it needs.
    pub fn query(&self, sql: &str) -> Result<DataBlock, KoreError> {
        let (res, rep) = self.query_with_report(sql);
        if let Ok(mut l) = self.last.lock() { *l = rep; }
        res
    }

    /// Run `sql` over full loads of every lazy table (the behaviour before
    /// pushdown: whole objects, then the SQL).
    pub fn query_full(&self, sql: &str) -> (Result<DataBlock, KoreError>, PushdownReport) {
        self.query_full_of(sql, None)
    }

    /// Like `query_full`, but with `only` set, load only those lazy tables.
    fn query_full_of(&self, sql: &str, only: Option<&HashSet<String>>) -> (Result<DataBlock, KoreError>, PushdownReport) {
        let mut rep = PushdownReport::default();
        let mut ctx = self.base.clone();
        for (name, t) in &self.lazy {
            if let Some(o) = only { if !o.contains(&name.to_lowercase()) { continue; } }
            match t.read(None, None) {
                Ok((b, n)) => {
                    rep.bytes_fetched += n;
                    rep.scans.push(TableScan { table: name.clone(), columns: None, row_groups: None, bytes_fetched: n });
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
                    Ok(b) => { rep.full_load_reason = Some(reason); return (Ok(b), rep); }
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
                    rep.scans.push(TableScan { table: name.clone(), columns: Some(cols), row_groups: rgs, bytes_fetched: n });
                    ctx.register(name, b);
                }
                Err(_) => { read_failed = true; break; }
            }
        }
        let res = if read_failed { Err(KoreError::InvalidArgument("pushdown read failed".into())) } else { ctx.query(sql) };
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
        match self.plan(sql) { Plan::Full(r) | Plan::FullNamed(r) => Err(r), Plan::Tables(t) => Ok(t) }
    }

    fn plan(&self, sql: &str) -> Plan {
        let head = leading_keyword(sql);
        if head != "SELECT" && head != "WITH" {
            return Plan::Full(format!("statement kind '{head}'"));
        }
        let q = match kore_sql::parse_query(sql.trim()) {
            Ok(q) => q,
            Err(_) => return Plan::Full("parse error".into()),
        };
        let words = sql_words(sql);
        if let Some(v) = words.iter().find(|w| self.base.view_exists(w)) {
            return Plan::Full(format!("view '{v}' in query"));
        }
        if let Some(r) = implicit_all_columns(&q) { return Plan::FullNamed(r); }
        let single = single_table_stmt(&q);
        let mut out = Vec::new();
        for (name, t) in &self.lazy {
            if !words.contains(&name.to_lowercase()) { continue; }
            let mut idx: Vec<usize> = (0..t.columns.len())
                .filter(|&i| words.contains(&t.columns[i].to_lowercase())).collect();
            if idx.is_empty() { idx.push(t.cheapest_column()); }
            let cols = idx.iter().map(|&i| t.columns[i].clone()).collect();
            let rgs = match single {
                Some(s) if s.from.name.eq_ignore_ascii_case(name) => prune_row_groups(t, s),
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
        } else { break; }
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
        let close = match c { '"' => Some('"'), '`' => Some('`'), '\'' => Some('\''), '[' => Some(']'), _ => None };
        if let Some(close) = close {
            if !word.is_empty() { out.insert(word.to_lowercase()); word.clear(); }
            let mut q = String::new();
            i += 1;
            while i < chars.len() {
                if chars[i] == close {
                    if close != ']' && i + 1 < chars.len() && chars[i + 1] == close { q.push(close); i += 2; continue; }
                    break;
                }
                q.push(chars[i]);
                i += 1;
            }
            // the content as one name, and the words inside it
            for w in sql_words_plain(&q) { out.insert(w); }
            out.insert(q.to_lowercase());
            i += 1;
            continue;
        }
        if c.is_alphanumeric() || c == '_' { word.push(c); } else if !word.is_empty() { out.insert(word.to_lowercase()); word.clear(); }
        i += 1;
    }
    if !word.is_empty() { out.insert(word.to_lowercase()); }
    out
}

fn sql_words_plain(s: &str) -> Vec<String> {
    s.split(|c: char| !(c.is_alphanumeric() || c == '_')).filter(|w| !w.is_empty()).map(|w| w.to_lowercase()).collect()
}

// ── AST checks ───────────────────────────────────────────────────────────────

/// Every statement of the query, nested ones included (cloned).
fn all_stmts(q: &Query) -> Vec<SelectStmt> {
    let mut todo: Vec<SelectStmt> = Vec::new();
    for c in &q.ctes { todo.push(c.body.clone()); }
    if let Some(b) = &q.body { todo.push(b.clone()); }
    for (_, s) in &q.set_ops { todo.push(s.clone()); }
    let mut out = Vec::new();
    while let Some(s) = todo.pop() {
        if let Some(sub) = &s.from.subquery { todo.push((**sub).clone()); }
        for j in &s.joins { if let Some(sub) = &j.table.subquery { todo.push((**sub).clone()); } }
        for (_, arm) in &s.set_ops { todo.push(arm.clone()); }
        for_each_expr(&s, &mut |e| match e {
            Expr::ScalarSubquery(x) | Expr::Exists { subquery: x, .. }
            | Expr::InSubquery { subquery: x, .. } | Expr::QuantSubquery { subquery: x, .. } => todo.push((**x).clone()),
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
    for j in &mut own.joins { j.table.subquery = None; }
    kore_sql::ast_walk::walk_stmt(&own, false, f);
    for lv in &s.lateral_views { kore_sql::ast_walk::walk_expr(&lv.expr, false, f); }
    for j in &s.joins { if let Some(p) = &j.push_filter { kore_sql::ast_walk::walk_expr(p, false, f); } }
    if let Some(p) = &s.from.push_filter { kore_sql::ast_walk::walk_expr(p, false, f); }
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
        Expr::Window { func: WindowFn::AggX { name, args, .. }, .. } if name.eq_ignore_ascii_case("COUNT") && args.len() == 1 => one(&args[0]),
        _ => 0,
    }
}

/// `Some(reason)` when the query can use columns it does not name.
fn implicit_all_columns(q: &Query) -> Option<String> {
    for s in all_stmts(q) {
        if s.projections.iter().any(|p| matches!(p, Projection::Star)) { return Some("SELECT *".into()); }
        if s.joins.iter().any(|j| j.natural) { return Some("NATURAL JOIN".into()); }
        if s.pivot.is_some() || s.unpivot.is_some() { return Some("PIVOT/UNPIVOT".into()); }
        let tables = std::iter::once(&s.from).chain(s.joins.iter().map(|j| &j.table));
        for t in tables {
            if !t.col_aliases.is_empty() && t.subquery.is_none() && t.values.is_none() {
                return Some("positional column aliases on a table".into());
            }
        }
        let (mut stars, mut counted) = (0usize, 0usize);
        for_each_expr(&s, &mut |e| { if is_star(e) { stars += 1; } counted += count_star_args(e); });
        if stars != counted { return Some("* outside COUNT(*)".into()); }
    }
    for o in &q.order_by {
        if kore_sql::ast_walk::any_node(&o.expr, &|e| is_star(e)) { return Some("* in ORDER BY".into()); }
    }
    None
}

/// The query's only statement when it is a plain single-table SELECT with no
/// CTE, set operation, join, FROM subquery, VALUES, LATERAL VIEW or subquery
/// expression.
fn single_table_stmt(q: &Query) -> Option<&SelectStmt> {
    if !q.ctes.is_empty() || !q.set_ops.is_empty() { return None; }
    let s = q.body.as_ref()?;
    if !s.set_ops.is_empty() || !s.joins.is_empty() || s.from.subquery.is_some() || s.from.values.is_some()
        || !s.lateral_views.is_empty() || s.pivot.is_some() || s.unpivot.is_some() { return None; }
    let mut sub = false;
    for_each_expr(s, &mut |e| if matches!(e, Expr::ScalarSubquery(_) | Expr::Exists { .. } | Expr::InSubquery { .. } | Expr::QuantSubquery { .. }) { sub = true; });
    if sub { None } else { Some(s) }
}

fn conjuncts<'a>(e: &'a Expr, out: &mut Vec<&'a Expr>) {
    match e {
        Expr::BinOp { op: BinOpKind::And, left, right } => { conjuncts(left, out); conjuncts(right, out); }
        other => out.push(other),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Cmp { Eq, Lt, Le, Gt, Ge }

/// `col op int` / `int op col` -> (column name, op as `col op lit`, literal).
fn simple_pred(e: &Expr) -> Option<(&str, Cmp, i64)> {
    let Expr::BinOp { op, left, right } = e else { return None };
    let cmp = match op {
        BinOpKind::Eq => Cmp::Eq, BinOpKind::Lt => Cmp::Lt, BinOpKind::Le => Cmp::Le,
        BinOpKind::Gt => Cmp::Gt, BinOpKind::Ge => Cmp::Ge, _ => return None,
    };
    match (left.as_ref(), right.as_ref()) {
        (Expr::Col(c) | Expr::QualCol(_, c), Expr::Int(v)) => Some((c.as_str(), cmp, *v)),
        (Expr::Int(v), Expr::Col(c) | Expr::QualCol(_, c)) => Some((c.as_str(), match cmp {
            Cmp::Eq => Cmp::Eq, Cmp::Lt => Cmp::Gt, Cmp::Le => Cmp::Ge, Cmp::Gt => Cmp::Lt, Cmp::Ge => Cmp::Le,
        }, *v)),
        _ => None,
    }
}

/// Leaf index of a top-level column that is a plain signed INT32/INT64 (decoded
/// as Int64 by kore-parquet), matched by name case-insensitively and uniquely.
fn int_leaf(t: &LazyParquetTable, name: &str) -> Option<usize> {
    use parquet::basic::{ConvertedType, Type as Phys};
    let hits: Vec<usize> = (0..t.columns.len()).filter(|&i| t.columns[i].eq_ignore_ascii_case(name)).collect();
    if hits.len() != 1 { return None; }
    let root = hits[0];
    let sd = t.meta.file_metadata().schema_descr();
    let leaves: Vec<usize> = (0..sd.num_columns()).filter(|&l| sd.get_column_root_idx(l) == root).collect();
    if leaves.len() != 1 { return None; }
    let d = sd.column(leaves[0]);
    if d.path().parts().len() != 1 || d.max_rep_level() != 0 { return None; }
    let conv = d.converted_type();
    let plain = d.logical_type_ref().is_none() && conv == ConvertedType::NONE;
    let ok = match d.physical_type() {
        Phys::INT32 => plain || conv == ConvertedType::INT_32,
        Phys::INT64 => plain || conv == ConvertedType::INT_64,
        _ => false,
    };
    if ok { Some(leaves[0]) } else { None }
}

/// (min, max) of a column chunk, if the statistics have both.
fn int_min_max(t: &LazyParquetTable, rg: usize, leaf: usize) -> Option<(i64, i64)> {
    use parquet::file::statistics::Statistics;
    match t.meta.row_group(rg).column(leaf).statistics()? {
        Statistics::Int32(s) => Some((*s.min_opt()? as i64, *s.max_opt()? as i64)),
        Statistics::Int64(s) => Some((*s.min_opt()?, *s.max_opt()?)),
        _ => None,
    }
}

/// True when no value in [min, max] satisfies `v op lit` (nulls never match).
fn proves_empty(min: i64, max: i64, op: Cmp, lit: i64) -> bool {
    match op {
        Cmp::Eq => lit < min || lit > max,
        Cmp::Gt => max <= lit,
        Cmp::Ge => max < lit,
        Cmp::Lt => min >= lit,
        Cmp::Le => min > lit,
    }
}

/// Row groups that may hold a matching row; `None` = all (no pruning).
fn prune_row_groups(t: &LazyParquetTable, s: &SelectStmt) -> Option<Vec<usize>> {
    let w = s.where_clause.as_ref()?;
    let mut cs = Vec::new();
    conjuncts(w, &mut cs);
    let preds: Vec<(usize, Cmp, i64)> = cs.iter().filter_map(|e| {
        let (c, op, v) = simple_pred(e)?;
        Some((int_leaf(t, c)?, op, v))
    }).collect();
    if preds.is_empty() { return None; }
    let n = t.meta.num_row_groups();
    let keep: Vec<usize> = (0..n).filter(|&rg| !preds.iter().any(|&(leaf, op, v)| {
        int_min_max(t, rg, leaf).map_or(false, |(lo, hi)| proves_empty(lo, hi, op, v))
    })).collect();
    if keep.len() == n { return None; }
    if keep.is_empty() {
        let smallest = (0..n).min_by_key(|&rg| t.row_group_bytes(rg))?;
        return Some(vec![smallest]);
    }
    Some(keep)
}

#[cfg(test)]
#[path = "pushdown_tests.rs"]
mod tests;
