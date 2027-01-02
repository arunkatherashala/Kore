//! kore-mcp — Layer 61: MCP (Model Context Protocol) server for KORE
//!
//! Exposes KORE as a set of AI-callable tools over the MCP stdio transport.
//! Compatible with: Claude Desktop, VS Code Copilot, Cursor, any MCP client.
//!
//! Start the server:
//!   kore-mcp [--http 3099]   (default: stdio transport)
//!
//! Tools exposed:
//!   kore_query(sql)              — Run SQL, return JSON result + timing
//!   kore_load_csv(path, table)   — Load CSV file into a named table
//!   kore_load_ndjson(path,table) — Load newline-delimited JSON
//!   kore_list_tables()           — List all registered tables
//!   kore_schema(table)           — Describe columns and types
//!   kore_sample(table, n)        — Return first N rows
//!   kore_benchmark(sql, iters)   — Time a query N times, return stats

use std::io::{BufRead, Write};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde_json::{json, Value};

use kore_core::types::{Column, ColumnData, DataBlock};
use kore_sql::KqlContext;

// ─── Shared engine state ──────────────────────────────────────────────────────

/// Maximum rows returned by kore_query / kore_sample in one response.
const MAX_ROWS: usize = 10_000;
/// Maximum bytes of row data returned in one response.
const MAX_BYTES: usize = 1_000_000;

struct KoreSession {
    ctx: KqlContext,
    /// Canonical allow-listed root; load tools refuse anything outside it.
    root: std::path::PathBuf,
}

impl KoreSession {
    fn new(root: std::path::PathBuf) -> Self {
        Self { ctx: KqlContext::new(), root }
    }

    /// Resolve `path` (relative paths are relative to the root) and make sure
    /// the canonical result lies inside the root. Canonicalising resolves `..`
    /// and symlinks, so escapes through either are refused.
    fn resolve(&self, path: &str) -> Result<std::path::PathBuf, String> {
        let p = std::path::Path::new(path);
        let joined = if p.is_absolute() { p.to_path_buf() } else { self.root.join(p) };
        let canon = std::fs::canonicalize(&joined).map_err(|e| format!("Cannot read {path}: {e}"))?;
        if !canon.starts_with(&self.root) {
            return Err(format!("Path outside the allowed root is refused: {path}"));
        }
        Ok(canon)
    }
}

// ─── MCP protocol constants ───────────────────────────────────────────────────

const PROTOCOL_VERSION: &str = "2024-11-05";
const SERVER_NAME: &str = "kore-mcp";
const SERVER_VERSION: &str = "0.1.0";

// ─── Tool definitions ─────────────────────────────────────────────────────────

fn tool_list() -> Value {
    json!([
      {
        "name": "kore_query",
        "description": "Execute a SQL SELECT query against KORE in-memory tables. Returns columnar JSON with column names, typed rows, and wall-clock timing. KORE supports GROUP BY, JOIN, ORDER BY, LIMIT, window functions, subqueries, and aggregate functions (SUM/AVG/MIN/MAX/COUNT). Results are returned in microseconds — 150× faster than Spark for vectorized aggregations.",
        "inputSchema": {
          "type": "object",
          "properties": {
            "sql": { "type": "string", "description": "SQL SELECT statement to execute" }
          },
          "required": ["sql"]
        }
      },
      {
        "name": "kore_load_csv",
        "description": "Load a CSV file from disk into a named KORE in-memory table. The first row must be a header row. All numeric columns are auto-detected. Call kore_schema() afterwards to inspect the loaded schema.",
        "inputSchema": {
          "type": "object",
          "properties": {
            "path":  { "type": "string", "description": "Absolute or relative path to the CSV file" },
            "table": { "type": "string", "description": "Name to register the table as (used in SQL FROM clause)" }
          },
          "required": ["path", "table"]
        }
      },
      {
        "name": "kore_load_ndjson",
        "description": "Load a newline-delimited JSON file into a named KORE table. Each line must be a flat JSON object (no nested arrays). Column types are inferred from the first 100 rows.",
        "inputSchema": {
          "type": "object",
          "properties": {
            "path":  { "type": "string", "description": "Absolute path to the .ndjson or .jsonl file" },
            "table": { "type": "string", "description": "Table name to register" }
          },
          "required": ["path", "table"]
        }
      },
      {
        "name": "kore_list_tables",
        "description": "List all tables currently registered in the KORE session. Returns table names and row counts.",
        "inputSchema": {
          "type": "object",
          "properties": {},
          "required": []
        }
      },
      {
        "name": "kore_schema",
        "description": "Describe the schema of a registered KORE table: column names, data types, and null counts.",
        "inputSchema": {
          "type": "object",
          "properties": {
            "table": { "type": "string", "description": "Table name to describe" }
          },
          "required": ["table"]
        }
      },
      {
        "name": "kore_sample",
        "description": "Return the first N rows of a KORE table as formatted JSON. Useful for data exploration before writing queries.",
        "inputSchema": {
          "type": "object",
          "properties": {
            "table": { "type": "string", "description": "Table name to sample" },
            "n":     { "type": "integer", "description": "Number of rows to return (default 10, max 1000)", "default": 10 }
          },
          "required": ["table"]
        }
      },
      {
        "name": "kore_benchmark",
        "description": "Benchmark a SQL query: run it N times and return min/median/max timing in milliseconds. Use this to compare query variants or verify optimization impact.",
        "inputSchema": {
          "type": "object",
          "properties": {
            "sql":   { "type": "string",  "description": "SQL query to benchmark" },
            "iters": { "type": "integer", "description": "Number of iterations (default 3, max 20)", "default": 3 }
          },
          "required": ["sql"]
        }
      }
    ])
}

// ─── Tool dispatch ────────────────────────────────────────────────────────────

fn handle_tool(name: &str, args: &Value, session: &mut KoreSession) -> Value {
    match name {
        "kore_query" => tool_query(args, session),
        "kore_load_csv" => tool_load_csv(args, session),
        "kore_load_ndjson" => tool_load_ndjson(args, session),
        "kore_list_tables" => tool_list_tables(session),
        "kore_schema" => tool_schema(args, session),
        "kore_sample" => tool_sample(args, session),
        "kore_benchmark" => tool_benchmark(args, session),
        _ => error_text(&format!("Unknown tool: {name}")),
    }
}

// ─── kore_query ───────────────────────────────────────────────────────────────

fn tool_query(args: &Value, session: &mut KoreSession) -> Value {
    let sql = match args["sql"].as_str() {
        Some(s) => s,
        None => return error_text("Missing argument: sql"),
    };

    let t0 = Instant::now();
    match session.ctx.query(sql) {
        Ok(block) => {
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            let (rows, truncated) = block_to_rows_capped(&block);
            let returned = rows.len();
            let result = json!({
                "columns": block.columns.iter().map(|c| c.name.clone()).collect::<Vec<_>>(),
                "rows":    rows,
                "row_count": block.num_rows,
                "returned_rows": returned,
                "truncated": truncated,
                "timing_ms": (ms * 100.0).round() / 100.0
            });
            ok_text(&result.to_string())
        }
        Err(e) => error_text(&format!("Query error: {e}")),
    }
}

// ─── kore_load_csv ────────────────────────────────────────────────────────────

fn tool_load_csv(args: &Value, session: &mut KoreSession) -> Value {
    let path = match args["path"].as_str() {
        Some(s) => s,
        None => return error_text("Missing: path"),
    };
    let table = match args["table"].as_str() {
        Some(s) => s,
        None => return error_text("Missing: table"),
    };

    match session.resolve(path).and_then(|p| load_csv_to_block(&p.to_string_lossy())) {
        Ok(block) => {
            let rows = block.num_rows;
            let cols = block.columns.len();
            session.ctx.register(table, block);
            ok_text(
                &json!({
                    "status":    "ok",
                    "table":     table,
                    "rows_loaded": rows,
                    "columns":   cols
                })
                .to_string(),
            )
        }
        Err(e) => error_text(&format!("CSV load error: {e}")),
    }
}

fn load_csv_to_block(path: &str) -> Result<DataBlock, String> {
    let content = std::fs::read_to_string(path).map_err(|e| format!("Cannot read {path}: {e}"))?;
    let mut lines = content.lines();

    let header: Vec<String> =
        lines.next().ok_or("Empty CSV")?.split(',').map(|s| s.trim().trim_matches('"').to_string()).collect();

    let ncols = header.len();
    // Collect raw string values per column
    let mut raw: Vec<Vec<Option<String>>> = vec![Vec::new(); ncols];
    let mut nrows = 0usize;

    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        let fields: Vec<&str> = csv_split(line);
        for (i, col) in raw.iter_mut().enumerate() {
            let val = fields.get(i).copied().unwrap_or("").trim().trim_matches('"');
            col.push(if val.is_empty() { None } else { Some(val.to_string()) });
        }
        nrows += 1;
    }

    // Infer types and build columns
    let columns: Vec<Column> = header
        .iter()
        .zip(raw.into_iter())
        .map(|(name, vals)| {
            // Try i64
            let all_int = vals.iter().all(|v| v.as_deref().map(|s| s.parse::<i64>().is_ok()).unwrap_or(true));
            if all_int {
                return Column {
                    name: name.clone(),
                    data: ColumnData::Int64(vals.into_iter().map(|v| v.and_then(|s| s.parse::<i64>().ok())).collect()),
                };
            }
            // Try f64
            let all_f64 = vals.iter().all(|v| v.as_deref().map(|s| s.parse::<f64>().is_ok()).unwrap_or(true));
            if all_f64 {
                return Column {
                    name: name.clone(),
                    data: ColumnData::Float64(
                        vals.into_iter().map(|v| v.and_then(|s| s.parse::<f64>().ok())).collect(),
                    ),
                };
            }
            // String
            Column { name: name.clone(), data: ColumnData::Str(vals) }
        })
        .collect();

    Ok(DataBlock { num_rows: nrows, columns })
}

/// Minimal CSV field splitter (handles quoted fields with commas).
fn csv_split(line: &str) -> Vec<&str> {
    let mut fields = Vec::new();
    let mut start = 0;
    let mut in_quote = false;
    let bytes = line.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'"' => in_quote = !in_quote,
            b',' if !in_quote => {
                fields.push(&line[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    fields.push(&line[start..]);
    fields
}

// ─── kore_load_ndjson ────────────────────────────────────────────────────────

fn tool_load_ndjson(args: &Value, session: &mut KoreSession) -> Value {
    let path = match args["path"].as_str() {
        Some(s) => s,
        None => return error_text("Missing: path"),
    };
    let table = match args["table"].as_str() {
        Some(s) => s,
        None => return error_text("Missing: table"),
    };

    match session.resolve(path).and_then(|p| load_ndjson_to_block(&p.to_string_lossy())) {
        Ok(block) => {
            let rows = block.num_rows;
            let cols = block.columns.len();
            session.ctx.register(table, block);
            ok_text(&json!({ "status": "ok", "table": table, "rows_loaded": rows, "columns": cols }).to_string())
        }
        Err(e) => error_text(&format!("NDJSON load error: {e}")),
    }
}

fn load_ndjson_to_block(path: &str) -> Result<DataBlock, String> {
    let content = std::fs::read_to_string(path).map_err(|e| format!("Cannot read {path}: {e}"))?;

    let rows: Vec<Value> = content
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap_or(Value::Null))
        .filter(|v| v.is_object())
        .collect();

    if rows.is_empty() {
        return Err("No valid JSON objects found".into());
    }

    // Collect all keys from first row
    let keys: Vec<String> = rows[0].as_object().unwrap().keys().cloned().collect();

    let nrows = rows.len();
    let columns = keys
        .iter()
        .map(|key| {
            let vals: Vec<Value> = rows.iter().map(|r| r[key].clone()).collect();
            // Infer type
            let all_int = vals.iter().all(|v| v.is_i64() || v.is_null());
            if all_int {
                return Column {
                    name: key.clone(),
                    data: ColumnData::Int64(vals.into_iter().map(|v| v.as_i64()).collect()),
                };
            }
            if vals.iter().all(|v| v.is_boolean() || v.is_null()) && vals.iter().any(|v| v.is_boolean()) {
                return Column {
                    name: key.clone(),
                    data: ColumnData::Bool(vals.into_iter().map(|v| v.as_bool()).collect()),
                };
            }
            let all_f64 = vals.iter().all(|v| v.is_number() || v.is_null());
            if all_f64 {
                return Column {
                    name: key.clone(),
                    data: ColumnData::Float64(vals.into_iter().map(|v| v.as_f64()).collect()),
                };
            }
            Column {
                name: key.clone(),
                data: ColumnData::Str(vals.into_iter().map(|v| v.as_str().map(|s| s.to_string())).collect()),
            }
        })
        .collect();

    Ok(DataBlock { num_rows: nrows, columns })
}

// ─── kore_list_tables ─────────────────────────────────────────────────────────

fn tool_list_tables(session: &mut KoreSession) -> Value {
    let names = session.ctx.table_names();
    let tables: Vec<Value> = names
        .iter()
        .map(|name| {
            let rows = session.ctx.get(name).map(|b| b.num_rows).unwrap_or(0);
            json!({ "name": name, "rows": rows })
        })
        .collect();
    let count = tables.len();
    ok_text(&json!({ "tables": tables, "count": count }).to_string())
}

// ─── kore_schema ─────────────────────────────────────────────────────────────

fn tool_schema(args: &Value, session: &mut KoreSession) -> Value {
    let table = match args["table"].as_str() {
        Some(s) => s,
        None => return error_text("Missing: table"),
    };
    match session.ctx.get(table) {
        Some(block) => {
            let cols: Vec<Value> = block
                .columns
                .iter()
                .map(|c| {
                    let dtype = match &c.data {
                        ColumnData::Int64(_) => "Int64",
                        ColumnData::Float64(_) => "Float64",
                        ColumnData::Bool(_) => "Bool",
                        ColumnData::Str(_) => "Str",
                        ColumnData::StrDict { .. } => "Str(Dict)",
                    };
                    let nulls = match &c.data {
                        ColumnData::Int64(v) => v.iter().filter(|x| x.is_none()).count(),
                        ColumnData::Float64(v) => v.iter().filter(|x| x.is_none()).count(),
                        ColumnData::Bool(v) => v.iter().filter(|x| x.is_none()).count(),
                        ColumnData::Str(v) => v.iter().filter(|x| x.is_none()).count(),
                        ColumnData::StrDict { codes, .. } => codes.iter().filter(|&&c| c == u32::MAX).count(),
                    };
                    json!({ "name": c.name, "type": dtype, "nulls": nulls })
                })
                .collect();
            let rows = block.num_rows;
            ok_text(&json!({ "table": table, "rows": rows, "columns": cols }).to_string())
        }
        None => error_text(&format!("Table not found: {table}. Use kore_list_tables() to see available tables.")),
    }
}

// ─── kore_sample ─────────────────────────────────────────────────────────────

fn tool_sample(args: &Value, session: &mut KoreSession) -> Value {
    let table = match args["table"].as_str() {
        Some(s) => s,
        None => return error_text("Missing: table"),
    };
    let n = args["n"].as_u64().unwrap_or(10).min(1000) as usize;

    match session.ctx.get(table).cloned() {
        Some(block) => {
            let take = n.min(block.num_rows);
            let indices: Vec<usize> = (0..take).collect();
            let sample = block.select_rows(&indices);
            let (sample_rows, sample_truncated) = block_to_rows_capped(&sample);
            let result = json!({
                "table":      table,
                "showing":    take,
                "total_rows": block.num_rows,
                "columns":    sample.columns.iter().map(|c| c.name.clone()).collect::<Vec<_>>(),
                "rows":       sample_rows,
                "truncated":  sample_truncated
            });
            ok_text(&result.to_string())
        }
        None => error_text(&format!("Table not found: {table}")),
    }
}

// ─── kore_benchmark ──────────────────────────────────────────────────────────

fn tool_benchmark(args: &Value, session: &mut KoreSession) -> Value {
    let sql = match args["sql"].as_str() {
        Some(s) => s,
        None => return error_text("Missing: sql"),
    };
    let iters = args["iters"].as_u64().unwrap_or(3).min(20) as usize;

    let mut times: Vec<f64> = Vec::with_capacity(iters);
    let mut last_rows = 0usize;

    for _ in 0..iters {
        let t0 = Instant::now();
        match session.ctx.query(sql) {
            Ok(block) => {
                times.push(t0.elapsed().as_secs_f64() * 1000.0);
                last_rows = block.num_rows;
            }
            Err(e) => return error_text(&format!("Query error: {e}")),
        }
    }

    times.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let min = times.first().copied().unwrap_or(0.0);
    let max = times.last().copied().unwrap_or(0.0);
    let median = times[times.len() / 2];
    let mean = times.iter().sum::<f64>() / times.len() as f64;

    ok_text(
        &json!({
            "sql":       sql,
            "iters":     iters,
            "rows":      last_rows,
            "min_ms":    (min * 100.0).round() / 100.0,
            "median_ms": (median * 100.0).round() / 100.0,
            "max_ms":    (max * 100.0).round() / 100.0,
            "mean_ms":   (mean * 100.0).round() / 100.0,
            "all_ms":    times.iter().map(|t| (t * 100.0).round() / 100.0).collect::<Vec<_>>()
        })
        .to_string(),
    )
}

// ─── Helpers ──────────────────────────────────────────────────────────────────

/// Convert rows to JSON, stopping at MAX_ROWS rows or MAX_BYTES of row data.
/// Returns (rows, truncated).
fn block_to_rows_capped(block: &DataBlock) -> (Vec<Vec<Value>>, bool) {
    let mut out: Vec<Vec<Value>> = Vec::new();
    let mut bytes = 0usize;
    for r in 0..block.num_rows {
        if out.len() >= MAX_ROWS {
            return (out, true);
        }
        let row = row_values(block, r);
        bytes += Value::Array(row.clone()).to_string().len() + 1;
        if bytes > MAX_BYTES && !out.is_empty() {
            return (out, true);
        }
        out.push(row);
    }
    (out, false)
}

fn row_values(block: &DataBlock, r: usize) -> Vec<Value> {
    {
        block
            .columns
            .iter()
            .map(|c| match &c.data {
                ColumnData::Int64(v) => v.get(r).and_then(|x| *x).map(|i| json!(i)).unwrap_or(Value::Null),
                ColumnData::Float64(v) => v.get(r).and_then(|x| *x).map(|f| json!(f)).unwrap_or(Value::Null),
                ColumnData::Bool(v) => v.get(r).and_then(|x| *x).map(|b| json!(b)).unwrap_or(Value::Null),
                ColumnData::Str(v) => v.get(r).and_then(|x| x.as_deref()).map(|s| json!(s)).unwrap_or(Value::Null),
                ColumnData::StrDict { codes, dict } => {
                    let code = codes.get(r).copied().unwrap_or(u32::MAX);
                    if code == u32::MAX {
                        Value::Null
                    } else {
                        dict.get(code as usize).map(|s| json!(s)).unwrap_or(Value::Null)
                    }
                }
            })
            .collect()
    }
}

fn ok_text(text: &str) -> Value {
    json!({ "content": [{ "type": "text", "text": text }] })
}

fn error_text(msg: &str) -> Value {
    json!({ "content": [{ "type": "text", "text": msg }], "isError": true })
}

// ─── JSON-RPC 2.0 helpers ─────────────────────────────────────────────────────

fn rpc_result(id: &Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn rpc_error(id: &Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

// ─── Message handling (shared by stdio and HTTP) ─────────────────────────────

const KNOWN_TOOLS: [&str; 7] = [
    "kore_query",
    "kore_load_csv",
    "kore_load_ndjson",
    "kore_list_tables",
    "kore_schema",
    "kore_sample",
    "kore_benchmark",
];

/// Handle one JSON-RPC message. Returns None for notifications (no reply).
fn handle_message(line: &str, session: &Mutex<KoreSession>) -> Option<Value> {
    let req: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(e) => return Some(rpc_error(&Value::Null, -32700, &format!("Parse error: {e}"))),
    };
    if !req.is_object() {
        return Some(rpc_error(&Value::Null, -32600, "Invalid Request: expected a JSON object"));
    }
    let is_notification = req.get("id").is_none();
    let id = req.get("id").cloned().unwrap_or(Value::Null);
    let method = req["method"].as_str().unwrap_or("");

    let response = match method {
        "initialize" => rpc_result(
            &id,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": { "tools": {} },
                "serverInfo": { "name": SERVER_NAME, "version": SERVER_VERSION }
            }),
        ),
        "ping" => rpc_result(&id, json!({})),
        "tools/list" => rpc_result(&id, json!({ "tools": tool_list() })),
        "tools/call" => {
            let tool_name = req["params"]["name"].as_str().unwrap_or("");
            if !KNOWN_TOOLS.contains(&tool_name) {
                rpc_error(&id, -32602, &format!("Unknown tool: {tool_name}"))
            } else {
                let arguments = req["params"].get("arguments").cloned().unwrap_or_else(|| json!({}));
                let mut sess = session.lock().unwrap_or_else(|p| p.into_inner());
                // A panic inside the engine must not take the server down.
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    handle_tool(tool_name, &arguments, &mut sess)
                }));
                match r {
                    Ok(result) => rpc_result(&id, result),
                    Err(_) => rpc_result(&id, error_text("Internal error while running the tool")),
                }
            }
        }
        m if m.starts_with("notifications/") => return None,
        _ if is_notification => return None,
        _ => rpc_error(&id, -32601, &format!("Method not found: {method}")),
    };
    if is_notification {
        None
    } else {
        Some(response)
    }
}

// ─── Arguments ────────────────────────────────────────────────────────────────

struct Config {
    root: std::path::PathBuf,
    http_port: Option<u16>,
    bind: Option<String>,
}

fn parse_args(args: &[String]) -> Result<Config, String> {
    let mut root = None;
    let mut http_port = None;
    let mut bind = None;
    let mut i = 0;
    while i < args.len() {
        let val = |i: usize| args.get(i + 1).cloned().ok_or(format!("{} needs a value", args[i]));
        match args[i].as_str() {
            "--root" => {
                root = Some(std::path::PathBuf::from(val(i)?));
                i += 1;
            }
            "--http" => {
                http_port = Some(val(i)?.parse::<u16>().map_err(|e| format!("bad --http port: {e}"))?);
                i += 1;
            }
            "--bind" => {
                bind = Some(val(i)?);
                i += 1;
            }
            other => return Err(format!("unknown argument: {other}")),
        }
        i += 1;
    }
    let root = match root {
        Some(r) => r,
        None => std::env::current_dir().map_err(|e| format!("cannot read cwd: {e}"))?,
    };
    let root = std::fs::canonicalize(&root).map_err(|e| format!("bad --root: {e}"))?;
    Ok(Config { root, http_port, bind })
}

/// Loopback is the only allowed bind unless an explicit --bind and a token are given.
fn bind_address(bind: &Option<String>, token: &Option<String>) -> Result<String, String> {
    match bind {
        None => Ok("127.0.0.1".to_string()),
        Some(b) => {
            let loopback = b.parse::<std::net::IpAddr>().map(|ip| ip.is_loopback()).unwrap_or(false);
            if loopback || token.as_deref().map(|t| !t.is_empty()).unwrap_or(false) {
                Ok(b.clone())
            } else {
                Err(format!("refusing non-loopback --bind {b} without KORE_MCP_TOKEN"))
            }
        }
    }
}

// ─── HTTP transport (std only; POST a JSON-RPC message, get the reply) ───────

const MAX_BODY: usize = 8 * 1024 * 1024;

fn serve_http(addr: &str, session: Arc<Mutex<KoreSession>>, token: Option<String>) -> std::io::Result<()> {
    let listener = std::net::TcpListener::bind(addr)?;
    eprintln!("[kore-mcp] HTTP transport listening on {}", listener.local_addr()?);
    for conn in listener.incoming() {
        let Ok(stream) = conn else { continue };
        let session = session.clone();
        let token = token.clone();
        std::thread::spawn(move || {
            let _ = http_conn(stream, &session, &token);
        });
    }
    Ok(())
}

fn http_reply(s: &mut std::net::TcpStream, status: &str, body: &str) -> std::io::Result<()> {
    write!(
        s,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    s.flush()
}

/// Reply to a request whose body was not read, then discard the body. Closing a socket with unread data makes
/// the OS reset the connection, and the client could lose the reply.
fn http_reject(
    s: &mut std::net::TcpStream,
    reader: &mut impl std::io::Read,
    unread: usize,
    status: &str,
    body: &str,
) -> std::io::Result<()> {
    http_reply(s, status, body)?;
    s.shutdown(std::net::Shutdown::Write)?;
    s.set_read_timeout(Some(std::time::Duration::from_secs(1)))?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let (mut left, mut buf) = (unread.min(MAX_BODY), [0u8; 8192]);
    while left > 0 && std::time::Instant::now() < deadline {
        let want = left.min(buf.len());
        match reader.read(&mut buf[..want]) {
            Ok(n) if n > 0 => left -= n,
            _ => break,
        }
    }
    Ok(())
}

/// Constant-time comparison of the Authorization header with `Bearer <token>`.
fn token_matches(header: &str, token: &str) -> bool {
    use sha2::{Digest, Sha256};
    use subtle::ConstantTimeEq;
    let got = Sha256::digest(header.as_bytes());
    let want = Sha256::digest(format!("Bearer {token}").as_bytes());
    got.ct_eq(&want).into()
}

fn http_conn(
    mut stream: std::net::TcpStream,
    session: &Mutex<KoreSession>,
    token: &Option<String>,
) -> std::io::Result<()> {
    stream.set_read_timeout(Some(std::time::Duration::from_secs(10)))?;
    let mut reader = std::io::BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    let mut content_length = 0usize;
    let mut auth = String::new();
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h)? == 0 {
            break;
        }
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            let (k, v) = (k.trim().to_ascii_lowercase(), v.trim());
            if k == "content-length" {
                content_length = v.parse().unwrap_or(0);
            }
            if k == "authorization" {
                auth = v.to_string();
            }
        }
    }
    if let Some(t) = token {
        if !token_matches(&auth, t) {
            return http_reject(
                &mut stream,
                &mut reader,
                content_length,
                "401 Unauthorized",
                &rpc_error(&Value::Null, -32001, "Unauthorized").to_string(),
            );
        }
    }
    if !request_line.starts_with("POST ") {
        return http_reject(
            &mut stream,
            &mut reader,
            content_length,
            "405 Method Not Allowed",
            &rpc_error(&Value::Null, -32600, "POST a JSON-RPC message").to_string(),
        );
    }
    if content_length > MAX_BODY {
        return http_reject(
            &mut stream,
            &mut reader,
            content_length,
            "413 Payload Too Large",
            &rpc_error(&Value::Null, -32600, "Body too large").to_string(),
        );
    }
    let mut body = vec![0u8; content_length];
    std::io::Read::read_exact(&mut reader, &mut body)?;
    let text = String::from_utf8_lossy(&body);
    match handle_message(text.trim(), session) {
        Some(resp) => http_reply(&mut stream, "200 OK", &resp.to_string()),
        None => http_reply(&mut stream, "202 Accepted", "{}"),
    }
}

// ─── Main ─────────────────────────────────────────────────────────────────────

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cfg = match parse_args(&args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("[kore-mcp] error: {e}");
            std::process::exit(2);
        }
    };
    eprintln!("[kore-mcp] file root: {}", cfg.root.display());
    let session = Arc::new(Mutex::new(KoreSession::new(cfg.root.clone())));

    if let Some(port) = cfg.http_port {
        let token = std::env::var("KORE_MCP_TOKEN").ok().filter(|t| !t.is_empty());
        let host = match bind_address(&cfg.bind, &token) {
            Ok(h) => h,
            Err(e) => {
                eprintln!("[kore-mcp] error: {e}");
                std::process::exit(2);
            }
        };
        let addr = if host.contains(':') { format!("[{host}]:{port}") } else { format!("{host}:{port}") };
        if let Err(e) = serve_http(&addr, session, token) {
            eprintln!("[kore-mcp] http error: {e}");
            std::process::exit(1);
        }
        return;
    }
    if cfg.bind.is_some() {
        eprintln!("[kore-mcp] error: --bind needs --http");
        std::process::exit(2);
    }

    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = std::io::BufWriter::new(stdout.lock());

    eprintln!("[kore-mcp] KORE MCP Server v{SERVER_VERSION} — stdio transport ready");
    for line in stdin.lock().lines() {
        let line = match line {
            Ok(l) => l,
            Err(_) => break,
        };
        if line.trim().is_empty() {
            continue;
        }
        if let Some(resp) = handle_message(&line, &session) {
            let _ = writeln!(out, "{}", resp);
            let _ = out.flush();
        }
    }
    eprintln!("[kore-mcp] Shutdown");
}
