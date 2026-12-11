// kore-self — kore_query.rs
//
// KORE SQL engine powering memory analysis.
//
// Converts Vec<Memory> → DataBlock → runs real KQL queries.
// This is what makes kore-self GENUINELY different:
// not HashMap word counting, but the same SQL engine that beats Apache Spark.
//
// Every analysis in dream.rs, consciousness.rs, predictive.rs runs through here.

use kore_core::{Column, DataBlock, Value};
use kore_sql::KqlContext;

use crate::Memory;

// ─── Core: memories → DataBlock ──────────────────────────────────────────────

/// Load all memories into a KORE DataBlock.
/// Schema: id(i64), kind(str), content(str), importance(f64), timestamp(str), tags(str)
pub fn memories_to_block(memories: &[Memory]) -> DataBlock {
    if memories.is_empty() {
        return DataBlock::empty();
    }
    let ids:        Vec<Option<i64>>    = memories.iter().map(|m| Some(m.id as i64)).collect();
    let kinds:      Vec<Option<String>> = memories.iter().map(|m| Some(m.kind.clone())).collect();
    let contents:   Vec<Option<String>> = memories.iter().map(|m| Some(m.content.clone())).collect();
    let importance: Vec<Option<f64>>    = memories.iter().map(|m| Some(m.importance)).collect();
    let timestamps: Vec<Option<String>> = memories.iter().map(|m| Some(m.timestamp.clone())).collect();
    let tags:       Vec<Option<String>> = memories.iter().map(|m| Some(m.tags.join(","))).collect();

    DataBlock::new(vec![
        Column::int64("id",         ids),
        Column::str_col("kind",     kinds),
        Column::str_col("content",  contents),
        Column::float64("importance", importance),
        Column::str_col("timestamp", timestamps),
        Column::str_col("tags",     tags),
    ]).expect("Memory DataBlock construction failed")
}

/// Run a KQL query on memories. Table name: "memories".
pub fn query(memories: &[Memory], sql: &str) -> Result<DataBlock, String> {
    let block = memories_to_block(memories);
    let mut ctx = KqlContext::new();
    ctx.register("memories", block);
    ctx.query(sql).map_err(|e| e.to_string())
}

/// Format a DataBlock as a human-readable table string. Used by self_query.
pub fn block_to_display(block: &DataBlock) -> String {
    if block.num_rows == 0 { return "(no rows)".to_string(); }
    let headers: Vec<String> = block.columns.iter().map(|c| c.name.clone()).collect();
    let rows = block_to_rows(block);
    let widths: Vec<usize> = headers.iter().enumerate()
        .map(|(i, h)| rows.iter().map(|r| r.get(i).map(|s| s.len()).unwrap_or(0)).max().unwrap_or(0).max(h.len()).min(60))
        .collect();
    let sep: String = widths.iter().map(|&w| "-".repeat(w+2)).collect::<Vec<_>>().join("+");
    let hdr: String = headers.iter().zip(&widths).map(|(h,&w)| format!(" {:w$} ", h)).collect::<Vec<_>>().join("|");
    let mut out = vec![sep.clone(), hdr, sep.clone()];
    for row in rows.iter().take(100) {
        let line: String = row.iter().zip(&widths).map(|(c,&w)| {
            let s = if c.len()>w { format!("{}…", crate::safety::trunc(c, w.saturating_sub(1))) } else { c.clone() };
            format!(" {:w$} ", s)
        }).collect::<Vec<_>>().join("|");
        out.push(line);
    }
    out.push(sep);
    out.push(if block.num_rows>100 { format!("... ({} rows total)", block.num_rows) } else { format!("{} rows", block.num_rows) });
    out.join("\n")
}

// ─── QF: typed JSON results (opt-in; text output above is unchanged) ────────

/// Paging for json mode: `(offset, limit)`.
pub type JsonPage = (usize, Option<usize>);

/// Read the optional `format` / `limit` / `offset` tool arguments.
/// `Ok(None)` = text mode (the default, output unchanged); `Ok(Some(page))` =
/// json mode. `limit` and `offset` are only read in json mode.
pub fn json_opts(args: &serde_json::Value) -> Result<Option<JsonPage>, String> {
    match args.get("format") {
        None | Some(serde_json::Value::Null) => return Ok(None),
        Some(f) => match f.as_str() {
            Some("text") => return Ok(None),
            Some("json") => {}
            _ => return Err("'format' must be \"text\" or \"json\"".into()),
        },
    }
    let num = |k: &str| -> Result<Option<usize>, String> {
        match args.get(k) {
            None | Some(serde_json::Value::Null) => Ok(None),
            Some(v) => v.as_u64().map(|n| Some(n as usize)).ok_or_else(|| format!("'{k}' must be a non-negative integer")),
        }
    };
    Ok(Some((num("offset")?.unwrap_or(0), num("limit")?)))
}

fn type_name(d: &kore_core::ColumnData) -> &'static str {
    match d {
        kore_core::ColumnData::Int64(_) => "int",
        kore_core::ColumnData::Float64(_) => "float",
        kore_core::ColumnData::Bool(_) => "bool",
        kore_core::ColumnData::Str(_) | kore_core::ColumnData::StrDict { .. } => "text",
    }
}

fn value_json(v: Value) -> serde_json::Value {
    match v {
        Value::Null => serde_json::Value::Null,
        Value::Int(n) => serde_json::Value::from(n),
        // shortest round-trip form, no rounding; NaN/inf have no JSON form and become null
        Value::Float(f) => serde_json::Number::from_f64(f).map(serde_json::Value::Number).unwrap_or(serde_json::Value::Null),
        Value::Bool(b) => serde_json::Value::Bool(b),
        Value::Str(s) => serde_json::Value::String(s),
        // arrays and maps (kore_core::Value since the engine sync) never come out of a DataBlock column
        v @ (Value::Array(_) | Value::Map(_)) => serde_json::Value::String(format!("{v:?}")),
    }
}

/// Every row of `block` (after `offset`, at most `limit`) as typed JSON:
/// `{"columns":[{"name","type"}],"rows":[[..]],"total_rows","offset","returned"}`.
pub fn block_to_json(block: &DataBlock, page: JsonPage) -> serde_json::Value {
    let (offset, limit) = page;
    let start = offset.min(block.num_rows);
    let end = limit.map_or(block.num_rows, |l| start.saturating_add(l).min(block.num_rows));
    let columns: Vec<serde_json::Value> = block.columns.iter()
        .map(|c| serde_json::json!({ "name": c.name, "type": type_name(&c.data) }))
        .collect();
    let rows: Vec<serde_json::Value> = (start..end)
        .map(|i| serde_json::Value::Array(block.columns.iter().map(|c| value_json(c.data.get_value(i))).collect()))
        .collect();
    serde_json::json!({ "columns": columns, "rows": rows, "total_rows": block.num_rows, "offset": start, "returned": end - start })
}

/// Run a KQL query, return rows as Vec<Vec<String>> for easy display.
pub fn query_rows(memories: &[Memory], sql: &str) -> Result<Vec<Vec<String>>, String> {
    let block = query(memories, sql)?;
    Ok(block_to_rows(&block))
}

// ─── Pre-built analytical queries ─────────────────────────────────────────────

/// Distribution of memory kinds with counts and average importance.
pub fn kind_distribution(memories: &[Memory]) -> Vec<(String, i64, f64)> {
    let sql = "SELECT kind, COUNT(*) AS cnt, AVG(importance) AS avg_imp \
               FROM memories GROUP BY kind ORDER BY cnt DESC";
    let Ok(block) = query(memories, sql) else { return vec![]; };
    extract_kind_rows(&block)
}

/// Top-k memories by importance.
pub fn top_by_importance(memories: &[Memory], k: usize) -> Vec<(String, String, f64)> {
    let sql = format!(
        "SELECT kind, content, importance FROM memories \
         ORDER BY importance DESC LIMIT {k}"
    );
    let Ok(block) = query(memories, &sql) else { return vec![]; };
    (0..block.num_rows).map(|i| {
        let kind    = col_str(&block, 0, i);
        let content = col_str(&block, 1, i);
        let imp     = col_f64(&block, 2, i);
        (kind, content, imp)
    }).collect()
}

/// Memories of a specific kind, ordered by importance desc.
pub fn by_kind(memories: &[Memory], kind: &str) -> Vec<(u64, String, f64)> {
    let sql = format!(
        "SELECT id, content, importance FROM memories \
         WHERE kind = {} ORDER BY importance DESC",
        crate::safety::sql_lit(kind)
    );
    let Ok(block) = query(memories, &sql) else { return vec![]; };
    (0..block.num_rows).map(|i| {
        let id  = col_i64(&block, 0, i) as u64;
        let con = col_str(&block, 1, i);
        let imp = col_f64(&block, 2, i);
        (id, con, imp)
    }).collect()
}

/// Average importance per kind — used by consciousness THINK phase.
pub fn importance_by_kind(memories: &[Memory]) -> Vec<(String, f64)> {
    let sql = "SELECT kind, AVG(importance) AS avg_imp \
               FROM memories GROUP BY kind ORDER BY avg_imp DESC";
    let Ok(block) = query(memories, &sql) else { return vec![]; };
    (0..block.num_rows).map(|i| (col_str(&block, 0, i), col_f64(&block, 1, i))).collect()
}

/// High-stakes memories (importance >= threshold) — used by shadow + dream.
pub fn high_importance(memories: &[Memory], threshold: f64) -> Vec<(String, String, f64)> {
    let sql = format!(
        "SELECT kind, content, importance FROM memories \
         WHERE importance >= {threshold:.2} ORDER BY importance DESC LIMIT 50"
    );
    let Ok(block) = query(memories, &sql) else { return vec![]; };
    (0..block.num_rows).map(|i| (col_str(&block,0,i), col_str(&block,1,i), col_f64(&block,2,i))).collect()
}

/// Recent memories (last N by id) — used by consciousness OBSERVE.
pub fn recent(memories: &[Memory], n: usize) -> Vec<(String, String, f64)> {
    let sql = format!(
        "SELECT kind, content, importance FROM memories \
         ORDER BY id DESC LIMIT {n}"
    );
    let Ok(block) = query(memories, &sql) else { return vec![]; };
    (0..block.num_rows).map(|i| (col_str(&block,0,i), col_str(&block,1,i), col_f64(&block,2,i))).collect()
}

/// Count memories by kind. Returns HashMap-equivalent as sorted Vec.
pub fn count_by_kind(memories: &[Memory]) -> Vec<(String, usize)> {
    kind_distribution(memories)
        .into_iter()
        .map(|(k, cnt, _)| (k, cnt as usize))
        .collect()
}

/// Total importance sum per kind — for identity model weighting.
pub fn importance_sum_by_kind(memories: &[Memory]) -> Vec<(String, f64)> {
    let sql = "SELECT kind, SUM(importance) AS total_imp \
               FROM memories GROUP BY kind ORDER BY total_imp DESC";
    let Ok(block) = query(memories, &sql) else { return vec![]; };
    (0..block.num_rows).map(|i| (col_str(&block, 0, i), col_f64(&block, 1, i))).collect()
}

/// Run an arbitrary KQL query and return a human-readable table string.
/// Used by the `self_query` MCP tool.
pub fn run_user_query(memories: &[Memory], sql: &str) -> String {
    match query(memories, sql) {
        Ok(block) => {
            if block.num_rows == 0 { return "(no rows)".to_string(); }
            let headers: Vec<String> = block.columns.iter().map(|c| c.name.clone()).collect();
            let rows = block_to_rows(&block);
            let widths: Vec<usize> = headers.iter().enumerate()
                .map(|(i, h)| {
                    let max_row = rows.iter()
                        .map(|r| r.get(i).map(|s| s.len()).unwrap_or(0))
                        .max().unwrap_or(0);
                    h.len().max(max_row).min(60)
                })
                .collect();
            let sep: String = widths.iter().map(|&w| "-".repeat(w + 2)).collect::<Vec<_>>().join("+");
            let header_line: String = headers.iter().zip(&widths)
                .map(|(h, &w)| format!(" {:w$} ", h))
                .collect::<Vec<_>>().join("|");
            let mut out = vec![sep.clone(), header_line, sep.clone()];
            for row in rows.iter().take(100) {
                let line: String = row.iter().zip(&widths)
                    .map(|(cell, &w)| {
                        let s = if cell.len() > w { format!("{}…", crate::safety::trunc(cell, w.saturating_sub(1))) } else { cell.clone() };
                        format!(" {:w$} ", s)
                    })
                    .collect::<Vec<_>>().join("|");
                out.push(line);
            }
            out.push(sep);
            if block.num_rows > 100 {
                out.push(format!("... ({} rows total, showing 100)", block.num_rows));
            } else {
                out.push(format!("{} rows", block.num_rows));
            }
            out.join("\n")
        }
        Err(e) => format!("Query error: {e}"),
    }
}

// ─── DataBlock helpers ────────────────────────────────────────────────────────

/// Positional column access helpers — avoid table-prefix naming issues
fn col_str(block: &DataBlock, col_idx: usize, row: usize) -> String {
    block.columns.get(col_idx)
        .map(|c| match c.data.get_value(row) {
            Value::Str(s) => s,
            Value::Null   => String::new(),
            v             => format!("{v:?}"),
        })
        .unwrap_or_default()
}
fn col_f64(block: &DataBlock, col_idx: usize, row: usize) -> f64 {
    block.columns.get(col_idx)
        .map(|c| match c.data.get_value(row) {
            Value::Float(f) => f,
            Value::Int(i)   => i as f64,
            _               => 0.0,
        })
        .unwrap_or(0.0)
}
fn col_i64(block: &DataBlock, col_idx: usize, row: usize) -> i64 {
    block.columns.get(col_idx)
        .map(|c| match c.data.get_value(row) {
            Value::Int(i)   => i,
            Value::Float(f) => f as i64,
            _               => 0,
        })
        .unwrap_or(0)
}

pub fn block_to_rows(block: &DataBlock) -> Vec<Vec<String>> {
    (0..block.num_rows).map(|i| {
        block.columns.iter().map(|c| match c.data.get_value(i) {
            Value::Null      => "NULL".to_string(),
            Value::Int(n)    => n.to_string(),
            Value::Float(f)  => format!("{f:.4}"),
            Value::Bool(b)   => b.to_string(),
            Value::Str(s)    => s,
            // arrays and maps (kore_core::Value since the engine sync) never come out of a DataBlock column
            v @ (Value::Array(_) | Value::Map(_)) => format!("{v:?}"),
        }).collect()
    }).collect()
}

fn str_val(block: &DataBlock, col: &str, row: usize) -> String {
    // Try exact name first, then "memories.<col>" prefix (KORE SQL table-qualified names)
    let col_ref = block.column(col)
        .or_else(|| block.column(&format!("memories.{col}")))
        .or_else(|| block.columns.iter().find(|c| c.name.ends_with(&format!(".{col}")) || c.name == col));
    col_ref
        .map(|c| match c.data.get_value(row) {
            Value::Str(s) => s,
            v             => format!("{v:?}"),
        })
        .unwrap_or_default()
}

fn f64_val(block: &DataBlock, col: &str, row: usize) -> f64 {
    let col_ref = block.column(col)
        .or_else(|| block.column(&format!("memories.{col}")))
        .or_else(|| block.columns.iter().find(|c| c.name.ends_with(&format!(".{col}")) || c.name == col));
    col_ref
        .map(|c| match c.data.get_value(row) {
            Value::Float(f) => f,
            Value::Int(i)   => i as f64,
            _               => 0.0,
        })
        .unwrap_or(0.0)
}

fn i64_val(block: &DataBlock, col: &str, row: usize) -> i64 {
    let col_ref = block.column(col)
        .or_else(|| block.column(&format!("memories.{col}")))
        .or_else(|| block.columns.iter().find(|c| c.name.ends_with(&format!(".{col}")) || c.name == col));
    col_ref
        .map(|c| match c.data.get_value(row) {
            Value::Int(i)   => i,
            Value::Float(f) => f as i64,
            _               => 0,
        })
        .unwrap_or(0)
}

fn extract_kind_rows(block: &DataBlock) -> Vec<(String, i64, f64)> {
    (0..block.num_rows).map(|i| {
        // Use positional access — columns are always (kind, cnt, avg_imp) in order
        let kind = match block.columns.get(0).map(|c| c.data.get_value(i)) {
            Some(Value::Str(s)) => s,
            _ => String::new(),
        };
        let cnt = match block.columns.get(1).map(|c| c.data.get_value(i)) {
            Some(Value::Int(n))   => n,
            Some(Value::Float(f)) => f as i64,
            _ => 0,
        };
        let avg = match block.columns.get(2).map(|c| c.data.get_value(i)) {
            Some(Value::Float(f)) => f,
            Some(Value::Int(n))   => n as f64,
            _ => 0.0,
        };
        (kind, cnt, avg)
    }).collect()
}

// ─── Value Display ────────────────────────────────────────────────────────────

trait ValueDisplay {
    fn to_string(&self) -> String;
    fn type_name(&self) -> &str;
}

impl ValueDisplay for Value {
    fn to_string(&self) -> String {
        match self {
            Value::Null      => "NULL".to_string(),
            Value::Int(n)    => n.to_string(),
            Value::Float(f)  => format!("{f:.4}"),
            Value::Bool(b)   => b.to_string(),
            Value::Str(s)    => s.clone(),
            v @ (Value::Array(_) | Value::Map(_)) => format!("{v:?}"),
        }
    }
    fn type_name(&self) -> &str {
        match self {
            Value::Null    => "null",
            Value::Int(_)  => "int",
            Value::Float(_)=> "float",
            Value::Bool(_) => "bool",
            Value::Str(_)  => "str",
            Value::Array(_) => "array",
            Value::Map(_)   => "map",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem(id: u64, kind: &str, content: &str) -> Memory {
        Memory { id, timestamp: "2026-01-01T00:00:00Z".into(), kind: kind.into(), content: content.into(), tags: vec![], importance: 0.5 }
    }

    #[test]
    fn by_kind_is_not_injectable() {
        let mems = vec![mem(1, "decision", "a"), mem(2, "it's", "b"), mem(3, "other", "c")];
        assert_eq!(by_kind(&mems, "decision").len(), 1);
        // The KORE lexer has no '' escape, so a quote in the value fails closed
        // (parse error -> no rows) instead of altering the query.
        assert!(by_kind(&mems, "it's").len() <= 1);
        // classic injection returns nothing instead of everything
        assert!(by_kind(&mems, "x' OR '1'='1").is_empty());
        assert!(by_kind(&mems, "x' OR 1=1 --").is_empty());
        assert!(by_kind(&mems, "'; DROP TABLE memories; --").is_empty());
        assert_eq!(by_kind(&mems, "other").len(), 1);
    }

    #[test]
    fn table_rendering_truncates_unicode_safely() {
        let mems = vec![mem(1, "conversation", &"😀日本語".repeat(40))];
        let blk = memories_to_block(&mems);
        let _ = block_to_display(&blk);
        let _ = run_user_query(&mems, "SELECT content FROM memories");
    }
}
