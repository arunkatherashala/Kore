//! `self_ask_data`: a question over user data becomes a proven answer (docs/ASK_DATA.md).
//!
//! Tables are loaded from `.kore` / `.parquet` / `.csv` files inside the allowed roots (same rule as
//! `self_ingest_*`). The SQL is the caller's, or comes from a `SqlProposer` (shipped: the deterministic
//! `TemplateProposer`; a model-backed proposer can implement the same trait). The query runs with
//! `SET verify = 'all'` and `SET evidence = on`; the evidence record is saved as `.kore` and the answer is
//! stored as one `ask_data` event in the versioned log. No proposer match = refusal, never a guess.

use crate::log_tools::{err, log_err, open, req_str, text};
use crate::safety;
use crate::ties::Check;
use crate::versioned::{self as vl, NewEvent};
use kore_core::{ColumnData, DataBlock};
use kore_sql::{EvidenceRecord, KqlContext, TableSource};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::Path;

pub const TOOLS: [&str; 1] = ["self_ask_data"];
pub const REFUSAL: &str = "cannot answer: need SQL or a model";
const MAX_ROWS: usize = 5_000_000;
const SHOW_ROWS: usize = 5;
const CELL_MAX: usize = 80;

// ─── schema + proposer seam ──────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct TableSchema {
    pub name: String,
    /// (column name, numeric?)
    pub columns: Vec<(String, bool)>,
}

/// Turns a question into SQL over the given schemas, or `None` when it cannot. A model-backed
/// proposer (Thinker seam) implements this too; it is not implemented here.
pub trait SqlProposer {
    fn name(&self) -> &str;
    fn propose(&self, question: &str, tables: &[TableSchema]) -> Option<String>;
    /// Same, with the loaded tables at hand (value linking); default: schemas only.
    fn propose_data(&self, question: &str, tables: &[TableSchema], _blocks: &[DataBlock]) -> Option<String> {
        self.propose(question, tables)
    }
    /// What must hold on the data for the last proposal to be the only answer (docs/TIES_R7.md).
    fn checks(&self, question: &str, tables: &[TableSchema]) -> Vec<Check>;
    /// Explainable proposers: the plan of the last proposal, or `{"refused": reason}`.
    fn explain(&self) -> Option<Value> {
        None
    }
}

/// Deterministic templates for common question shapes; reads only the schemas.
pub struct TemplateProposer;

pub(crate) fn ident_ok(s: &str) -> bool {
    let mut c = s.chars();
    matches!(c.next(), Some(x) if x.is_ascii_alphabetic() || x == '_') && c.all(|x| x.is_ascii_alphanumeric() || x == '_')
}

/// The one way a table, column or output name gets into generated SQL.
pub(crate) fn qi(name: &str) -> String { format!("\"{}\"", name.replace('"', "\"\"")) }

pub(crate) fn schema_of(name: &str, b: &DataBlock) -> TableSchema {
    TableSchema {
        name: name.to_string(),
        columns: b.columns.iter().map(|c| (c.name.clone(), matches!(c.data, ColumnData::Int64(_) | ColumnData::Float64(_)))).collect(),
    }
}

fn tokens(q: &str) -> Vec<String> {
    q.to_lowercase()
        .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '-'))
        .filter(|t| !t.is_empty())
        .map(|t| t.trim_matches('-').to_string())
        .filter(|t| !t.is_empty())
        .collect()
}

impl TemplateProposer {
    fn find_col(t: &TableSchema, tok: &str) -> Option<(String, bool)> {
        let stem = tok.strip_suffix("es").filter(|s| s.len() > 2);
        let stem1 = tok.strip_suffix('s').filter(|s| s.len() > 1);
        t.columns.iter().find(|(c, _)| {
            let c = c.to_lowercase();
            c == tok || Some(c.as_str()) == stem1 || Some(c.as_str()) == stem
        }).cloned()
    }
    fn cols_in(t: &TableSchema, toks: &[String]) -> Vec<(String, bool)> {
        let mut out: Vec<(String, bool)> = Vec::new();
        for k in toks {
            if let Some(c) = Self::find_col(t, k) {
                if !out.iter().any(|o| o.0 == c.0) { out.push(c); }
            }
        }
        out
    }
    fn date_col(t: &TableSchema) -> Option<String> {
        t.columns.iter().find(|(c, n)| {
            let c = c.to_lowercase();
            !*n && (c.contains("date") || c.contains("time") || c.ends_with("_at") || c == "day")
        }).map(|c| c.0.clone())
    }
    fn is_date(s: &str) -> bool {
        let b = s.as_bytes();
        b.len() == 10 && b[4] == b'-' && b[7] == b'-' && s.chars().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
    }
    fn split_at<'a>(toks: &'a [String], words: &[&str]) -> Option<(&'a [String], &'a [String])> {
        toks.iter().position(|t| words.contains(&t.as_str())).map(|i| (&toks[..i], &toks[i + 1..]))
    }
    fn agg_of(toks: &[String]) -> Option<&'static str> {
        for t in toks {
            match t.as_str() {
                "total" | "sum" => return Some("SUM"),
                "average" | "avg" | "mean" => return Some("AVG"),
                "max" | "maximum" | "highest" | "largest" => return Some("MAX"),
                "min" | "minimum" | "lowest" | "smallest" => return Some("MIN"),
                _ => {}
            }
        }
        None
    }
    fn counting(toks: &[String]) -> bool {
        toks.iter().any(|t| t == "count" || t == "many" || t == "number")
    }

    /// The SQL, and for "top N" and "latest" what must hold for it to be the only answer.
    fn propose_one(t: &TableSchema, q: &[String]) -> Option<(String, Vec<Check>)> {
        let tn = &qi(&t.name);
        let sure = |sql: String| Some((sql, Vec::new()));
        let measure = |toks: &[String]| Self::cols_in(t, toks).into_iter().find(|c| c.1).map(|c| c.0);
        let any_col = |toks: &[String]| Self::cols_in(t, toks).into_iter().next().map(|c| c.0);
        // count distinct C
        if let Some(i) = q.iter().position(|w| w == "distinct" || w == "unique") {
            if Self::counting(&q[..i]) {
                let c = any_col(&q[i + 1..])?;
                return sure(format!("SELECT COUNT(DISTINCT {}) AS {} FROM {tn}", qi(&c), qi(&format!("distinct_{c}"))));
            }
            return None;
        }
        // top N Y by X
        if let Some(i) = q.iter().position(|w| w == "top") {
            let n: usize = q.get(i + 1)?.parse().ok().filter(|n| *n > 0 && *n <= 1000)?;
            let (pre, post) = Self::split_at(&q[i + 2..], &["by"])?;
            let y = any_col(pre)?;
            let x = measure(post)?;
            let (y, s) = (qi(&y), qi(&format!("total_{x}")));
            let ranked = format!("SELECT {y}, SUM({}) AS {s} FROM {tn} GROUP BY {y} ORDER BY {s} DESC, {y}", qi(&x));
            return Some((format!("{ranked} LIMIT {n}"), vec![Check::Cut { sql: format!("{ranked} LIMIT {}", n + 1), n }]));
        }
        // latest X per K
        if let Some(i) = q.iter().position(|w| w == "latest" || w == "recent" || w == "last") {
            let d = Self::date_col(t)?;
            let (pre, post) = Self::split_at(&q[i + 1..], &["per", "each", "by"])?;
            let x = any_col(pre).filter(|x| *x != d)?;
            let k = any_col(post).filter(|k| *k != x && *k != d)?;
            let (k, x, d) = (qi(&k), qi(&x), qi(&d));
            return Some((format!(
                "SELECT t.{k}, t.{x}, t.{d} FROM {tn} t JOIN (SELECT {k} AS k0, MAX({d}) AS d0 FROM {tn} GROUP BY {k}) m ON t.{k} = m.k0 AND t.{d} = m.d0 ORDER BY t.{k}"
            ), vec![Check::OnePerGroup { sql: format!("SELECT {k}, {d} FROM {tn} QUALIFY RANK() OVER (PARTITION BY {k} ORDER BY {d} DESC) = 1") }]));
        }
        // ... between D1 and D2
        if let Some(i) = q.iter().position(|w| w == "between" || w == "from") {
            let dates: Vec<&String> = q[i + 1..].iter().filter(|w| Self::is_date(w)).collect();
            if dates.len() != 2 { return None; }
            let d = Self::date_col(t)?;
            let (a, b, d) = (dates[0], dates[1], qi(&d));
            let filter = format!("WHERE {d} >= '{a}' AND {d} <= '{b}'");
            if let Some(agg) = Self::agg_of(&q[..i]) {
                let x = measure(&q[..i])?;
                return sure(format!("SELECT {agg}({}) AS {} FROM {tn} {filter}", qi(&x), qi(&format!("{}_{x}", agg.to_lowercase()))));
            }
            if Self::counting(&q[..i]) {
                return sure(format!("SELECT COUNT(*) AS {} FROM {tn} {filter}", qi("row_count")));
            }
            return None;
        }
        let by = Self::split_at(q, &["by", "per"]);
        // AGG X by Y | AGG X
        if let Some(agg) = Self::agg_of(q) {
            let (pre, post) = by.unwrap_or((q, &[]));
            let x = measure(pre)?;
            let a = qi(&format!("{}_{x}", agg.to_lowercase()));
            if post.is_empty() {
                return if by.is_some() { None } else { sure(format!("SELECT {agg}({}) AS {a} FROM {tn}", qi(&x))) };
            }
            let y = any_col(post).filter(|y| *y != x)?;
            let y = qi(&y);
            return sure(format!("SELECT {y}, {agg}({}) AS {a} FROM {tn} GROUP BY {y} ORDER BY {y}", qi(&x)));
        }
        // count by Y | how many rows
        if Self::counting(q) {
            if let Some((_, post)) = by {
                let y = qi(&any_col(post)?);
                return sure(format!("SELECT {y}, COUNT(*) AS {} FROM {tn} GROUP BY {y} ORDER BY {y}", qi("row_count")));
            }
            if q.iter().any(|w| matches!(w.as_str(), "rows" | "records" | "entries")) {
                return sure(format!("SELECT COUNT(*) AS {} FROM {tn}", qi("row_count")));
            }
        }
        None
    }
}

impl SqlProposer for TemplateProposer {
    fn name(&self) -> &str { "template" }
    fn propose(&self, question: &str, tables: &[TableSchema]) -> Option<String> {
        Self::read(question, tables).map(|p| p.0)
    }
    fn checks(&self, question: &str, tables: &[TableSchema]) -> Vec<Check> {
        Self::read(question, tables).map(|p| p.1).unwrap_or_default()
    }
}

impl TemplateProposer {
    fn read(question: &str, tables: &[TableSchema]) -> Option<(String, Vec<Check>)> {
        let q = tokens(question);
        let ok: Vec<&TableSchema> = tables.iter().filter(|t| ident_ok(&t.name) && t.columns.iter().all(|c| ident_ok(&c.0))).collect();
        let t = if ok.len() == 1 && tables.len() == 1 {
            ok[0]
        } else {
            let named: Vec<&&TableSchema> = ok.iter().filter(|t| q.iter().any(|w| *w == t.name.to_lowercase())).collect();
            if named.len() != 1 { return None; }
            named[0]
        };
        Self::propose_one(t, &q)
    }
}

// ─── loading ─────────────────────────────────────────────────────────────────

/// Read a .kore file of any supported kind: a canonical kore-3 file (KORE2 envelope, ids 7-9 included) goes
/// through the shared canonical reader of kore-store, everything else through `KoreReader` exactly as before.
pub fn read_kore_any(bytes: &[u8]) -> Result<DataBlock, kore_core::KoreError> {
    if bytes.starts_with(b"KORE2 offset=") { kore_store::canonical::read(bytes) } else { kore_store::KoreReader::from_bytes(bytes) }
}

fn load_file(path: &Path) -> Result<(DataBlock, &'static str), String> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "kore" => {
            let bytes = std::fs::read(path).map_err(|e| format!("cannot read: {e}"))?;
            Ok((read_kore_any(&bytes).map_err(|e| format!("not a readable .kore file: {e}"))?, "kore"))
        }
        "parquet" => {
            let mut blocks = Vec::new();
            kore_parquet::read_batches(path, MAX_ROWS, 131_072, |b| { blocks.push(b); Ok(()) })?;
            let b = if blocks.len() == 1 { blocks.pop().unwrap() } else { DataBlock::concat(blocks).map_err(|e| e.to_string())? };
            Ok((b, "parquet"))
        }
        "csv" => Ok((csv_block(&std::fs::read_to_string(path).map_err(|e| format!("cannot read: {e}"))?)?, "csv")),
        _ => Err("only .kore, .parquet and .csv files can be asked".into()),
    }
}

/// CSV with a header row; a column is Int64 when every non-empty cell parses as an integer, Float64 when
/// every one parses as a number, else text. Empty cells are NULL.
pub fn csv_block(s: &str) -> Result<DataBlock, String> {
    let rows = crate::csvio::parse(s)?;
    let (head, body) = rows.split_first().ok_or("the CSV file is empty")?;
    if body.len() > MAX_ROWS { return Err(format!("more than {MAX_ROWS} rows")); }
    let mut cols = Vec::new();
    for (i, name) in head.iter().enumerate() {
        let cells: Vec<Option<&str>> = body.iter().map(|r| r.get(i).map(|c| c.trim()).filter(|c| !c.is_empty())).collect();
        let data = if cells.iter().flatten().all(|c| c.parse::<i64>().is_ok()) {
            ColumnData::Int64(cells.iter().map(|c| c.and_then(|c| c.parse().ok())).collect())
        } else if cells.iter().flatten().all(|c| c.parse::<f64>().map_or(false, |f| f.is_finite())) {
            ColumnData::Float64(cells.iter().map(|c| c.and_then(|c| c.parse().ok())).collect())
        } else {
            ColumnData::Str(cells.iter().map(|c| c.map(str::to_string)).collect())
        };
        cols.push(kore_core::Column { name: name.trim().to_string(), data });
    }
    DataBlock::new(cols).map_err(|e| e.to_string())
}

fn register(ctx: &mut KqlContext, name: &str, path: &Path) -> Result<DataBlock, String> {
    let (block, kind) = load_file(path)?;
    let loc = path.to_string_lossy().into_owned();
    let mut src = TableSource::new(kind, &loc);
    src.rows_read = block.num_rows as u64;
    ctx.register(name, block.clone());
    ctx.set_table_source(name, src);
    Ok(block)
}

fn read_only(sql: &str) -> bool {
    let s = sql.trim().trim_end_matches(';').trim();
    let first = s.split_whitespace().next().unwrap_or("").to_ascii_uppercase();
    (first == "SELECT" || first == "WITH") && !s.contains(';')
}

/// sha256 over the SQL, every input (table, rows, content hash) and the result hash; 32 hex digits.
pub fn evidence_hash(rec: &EvidenceRecord) -> String {
    let mut h = Sha256::new();
    h.update(rec.sql.as_bytes());
    for i in &rec.inputs {
        h.update(format!("\n{}|{}|{}", i.table, i.rows, i.content_hash).as_bytes());
    }
    h.update(format!("\n{}|{}|{}", rec.result_rows, rec.result_cols, rec.result_hash).as_bytes());
    h.finalize().iter().take(16).map(|b| format!("{b:02x}")).collect()
}

/// Load the recorded inputs again (through the allowed-root check), check their content hashes, run the
/// SQL, hash the result; returns the recomputed evidence hash.
pub fn replay(owner: &str, rec: &EvidenceRecord) -> Result<String, String> {
    let mut ctx = KqlContext::new();
    ctx.set_dquote_strings(false);
    for i in &rec.inputs {
        let (canon, _, _) = crate::ingest_tools::resolve_input(owner, &i.source.location).map_err(|e| e.to_string())?;
        let b = register(&mut ctx, &i.table, &canon)?;
        let h = kore_sql::evidence::content_hash(&b);
        if h != i.content_hash {
            return Err(format!("input {} changed: content hash {h} != recorded {}", i.table, i.content_hash));
        }
    }
    let out = kore_sql::execute(&rec.sql, &ctx).map_err(|e| e.to_string())?;
    let mut again = rec.clone();
    again.result_rows = out.num_rows as u64;
    again.result_cols = out.columns.len() as u64;
    again.result_hash = kore_sql::evidence::result_hash(&out, rec.ordered);
    Ok(evidence_hash(&again))
}

// ─── the tool ────────────────────────────────────────────────────────────────

pub struct Answer {
    pub sql: String,
    pub proposer: String,
    pub block: DataBlock,
    pub verify: String,
    pub record: EvidenceRecord,
    pub explain: Option<Value>,
}

/// Resolve every path (allowed roots) before reading any file, then load each table into a fresh context.
pub(crate) fn load_tables(owner: &str, tables: &[(String, String)]) -> Result<(KqlContext, Vec<TableSchema>, Vec<DataBlock>), String> {
    if tables.is_empty() { return Err("'tables' must list at least one {name, path}".into()); }
    let mut resolved = Vec::new();
    for (name, path) in tables {
        if !ident_ok(name) { return Err(format!("table name '{}' must be a plain identifier", safety::trunc(name, 60))); }
        let (canon, _, _) = crate::ingest_tools::resolve_input(owner, path)
            .map_err(|e| e.get("content").and_then(|c| c[0]["text"].as_str()).map(str::to_string).unwrap_or_else(|| e.to_string()))?;
        resolved.push((name.clone(), canon));
    }
    let mut ctx = KqlContext::new();
    ctx.set_dquote_strings(false);
    let mut schemas = Vec::new();
    let mut blocks = Vec::new();
    for (name, canon) in &resolved {
        let b = register(&mut ctx, name, canon).map_err(|e| format!("table {name}: {e}"))?;
        schemas.push(schema_of(name, &b));
        blocks.push(b);
    }
    Ok((ctx, schemas, blocks))
}

/// Run the pipeline without storing (used by the tool and by tests).
pub fn answer(owner: &str, question: &str, tables: &[(String, String)], sql: Option<&str>, proposer: &dyn SqlProposer) -> Result<Answer, String> {
    let (ctx, schemas, blocks) = load_tables(owner, tables)?;
    let (sql, by) = match sql.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => (s.trim_end_matches(';').trim().to_string(), "caller".to_string()),
        None => match proposer.propose_data(question, &schemas, &blocks) {
            Some(s) => (s, proposer.name().to_string()),
            None => {
                let why = proposer.explain().and_then(|e| e["refused"].as_str().map(str::to_string));
                return Err(match why { Some(w) => format!("{REFUSAL} (reasoner: {w})"), None => REFUSAL.to_string() });
            }
        },
    };
    let explain = if by == "caller" { None } else { proposer.explain() };
    if !read_only(&sql) { return Err("only one read-only SELECT / WITH statement can be asked".into()); }
    kore_sql::execute("SET verify = 'all'", &ctx).map_err(|e| e.to_string())?;
    kore_sql::execute("SET evidence = on", &ctx).map_err(|e| e.to_string())?;
    let block = kore_sql::execute(&sql, &ctx).map_err(|e| format!("query failed: {e}"))?;
    let st = ctx.verify_stats();
    let verify = if st.mismatches > 0 {
        "mismatch (reference answer returned)"
    } else if st.reference_errors > 0 {
        "reference_error"
    } else if st.checked == 0 {
        "unchecked"
    } else {
        "ok"
    };
    let record = ctx.last_evidence().ok_or("the engine left no evidence record")?;
    if by != "caller" {
        // after the record is taken: the checks run on the same tables, their queries are not the answer's evidence
        let tables = || schemas.iter().map(|s| s.name.clone()).zip(blocks.iter().cloned()).collect();
        crate::ties::settle(&ctx, &tables, &sql, &block, &proposer.checks(question, &schemas))?;
    }
    Ok(Answer { sql, proposer: by, block, verify: verify.into(), record, explain })
}

fn first_rows(b: &DataBlock) -> Value {
    let rows = crate::kore_query::block_to_rows(b);
    Value::Array(rows.into_iter().take(SHOW_ROWS).map(|r| Value::Array(r.into_iter().map(|c| Value::String(safety::trunc(&c, CELL_MAX).to_string())).collect())).collect())
}

pub fn handle(_name: &str, args: &Value, owner: &str) -> Result<Value, Value> {
    let question = req_str(args, "question")?;
    let tables: Vec<(String, String)> = args.get("tables").and_then(|v| v.as_array()).ok_or_else(|| err("'tables' is required: [{name, path}]"))?
        .iter()
        .map(|t| Some((t.get("name")?.as_str()?.to_string(), t.get("path")?.as_str()?.to_string())))
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| err("every table needs 'name' and 'path' strings"))?;
    let sql = args.get("sql").and_then(|v| v.as_str());
    let reasoner = crate::reasoner::ReasonerProposer::load(owner, crate::reasoner::today_days(&vl::now_iso()));
    let a = answer(owner, question, &tables, sql, &reasoner).map_err(|e| {
        if e.starts_with(REFUSAL) {
            crate::aliaslearn::log_opportunity(owner, question, &e);
        }
        let queued = if e.starts_with(REFUSAL) { crate::llmbridge::on_refusal(owner, question, &tables) } else { None };
        err(match queued { Some(id) => format!("{e} (queued for an LLM source: {id})"), None => e })
    })?;
    let learned = match (sql.is_some(), args.get("learn").and_then(|v| v.as_bool())) {
        (true, Some(true)) => Some(crate::reasoner::learn(owner, question, &tables, &a.sql, reasoner.today).unwrap_or_else(|e| json!({ "learned": false, "reason": e }))),
        _ => None,
    };
    let confirmed = match (a.proposer == "reasoner", args.get("confirm").and_then(|v| v.as_bool())) {
        (true, Some(c)) => Some(crate::reasoner::confirm(owner, question, &tables, c, reasoner.today).unwrap_or_else(|e| json!({ "confirmed": false, "reason": e }))),
        _ => None,
    };
    let ehash = evidence_hash(&a.record);
    let dir = safety::owner_dir(owner).join("ask_evidence");
    std::fs::create_dir_all(&dir).map_err(|e| err(format!("cannot create evidence dir: {e}")))?;
    let file = dir.join(format!("{ehash}.kore"));
    kore_sql::evidence::save(&a.record, &file).map_err(|e| err(format!("cannot save evidence: {e}")))?;
    let cols: Vec<String> = a.block.columns.iter().map(|c| c.name.clone()).collect();
    let mut out = json!({
        "question": question,
        "sql": a.sql,
        "proposer": a.proposer,
        "columns": cols,
        "row_count": a.block.num_rows,
        "first_rows": first_rows(&a.block),
        "verify": a.verify,
        "result_hash": a.record.result_hash,
        "evidence_hash": ehash,
        "evidence_file": file.to_string_lossy(),
    });
    if let Some(p) = &a.explain { out["plan"] = p.clone(); }
    if let Some(l) = learned { out["learning"] = l; }
    if let Some(c) = confirmed { out["confirm"] = c; }
    let red = crate::redact::Redactor::load(&safety::owner_dir(owner)).redact(&out.to_string());
    let ev = NewEvent { source: "ask".into(), occurred_at: vl::now_iso(), kind: "statement".into(), text: red.text.clone(), tags: vec!["ask_data".into()], redacted: red.changed() };
    let mut log = open(owner)?;
    let info = log.append_events(&[ev]).map_err(log_err)?;
    out["event_id"] = json!(info.event_ids.first());
    out["version"] = json!(info.version);
    Ok(text(out))
}

pub fn tool_defs() -> Vec<Value> {
    vec![json!({ "name": "self_ask_data",
      "description": "Answer a question over local .kore / Parquet / CSV tables (paths inside an allowed root) with SQL run under verify=all and evidence=on; stores question, SQL, result summary, verify status and evidence hash as an event. SQL comes from the caller or a deterministic template proposer; otherwise it refuses: cannot answer: need SQL or a model",
      "inputSchema": { "type": "object", "properties": {
        "question": { "type": "string" },
        "tables": { "type": "array", "items": { "type": "object", "properties": { "name": { "type": "string" }, "path": { "type": "string" } }, "required": ["name", "path"] } },
        "sql": { "type": "string", "description": "optional read-only SELECT / WITH; when absent the KORE Reasoner proposes one (docs/REASONER.md)" },
        "learn": { "type": "boolean", "description": "with sql: teach the reasoner this question -> SQL (aliases and mapping stored as .kore)" },
        "confirm": { "type": "boolean", "description": "the reasoner's answer was right (true) or wrong (false): promote or demote what it used" }
      }, "required": ["question", "tables"] } })]
}
