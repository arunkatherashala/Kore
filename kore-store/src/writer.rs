//! KoreWriter — serialize a DataBlock to bytes / a file.

use std::env;
use std::io::{self, Write};
use kore_core::{ColumnData, DataBlock};
use crate::{Compression, DType, MAGIC, VERSION, compress};

const READABLE_TRAILER_BEGIN: &str = "\nKORE-READABLE-BEGIN\n";
const READABLE_TRAILER_END: &str = "KORE-READABLE-END\n";
const READABLE_FOOTER_PREFIX: &str = "KORE-READABLE-FOOTER trailer_len=";
const READABLE_PREVIEW_ROWS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadableMode {
    None,
    Preview,
    Full,
}

/// Try LZ4 on top of already-encoded bytes.
/// Returns (Compression::Lz4, compressed) if LZ4 shrinks data, else original.
fn try_lz4(comp: Compression, data: Vec<u8>) -> (Compression, Vec<u8>) {
    if data.len() < 64 { return (comp, data); }  // not worth it for tiny cols
    let compressed = lz4_flex::compress_prepend_size(&data);
    if compressed.len() < data.len() {
        // Encode the original comp type in first byte so reader can round-trip
        let mut out = vec![comp as u8];
        out.extend_from_slice(&compressed);
        (Compression::Lz4, out)
    } else {
        (comp, data)
    }
}

pub struct KoreWriter;

impl KoreWriter {
    /// Serialize a DataBlock to a byte buffer.
    pub fn to_bytes(block: &DataBlock) -> Vec<u8> {
        let mut buf = Vec::new();
        KoreWriter::write_to(&mut buf, block).expect("in-memory write never fails");
        buf
    }

    /// Serialize to any `Write` target.
    pub fn write_to<W: Write>(w: &mut W, block: &DataBlock) -> io::Result<()> {
        let num_cols = block.columns.len() as u32;
        let num_rows = block.num_rows as u64;
        let readable_mode = readable_mode_from_env();

        // ── Header ────────────────────────────────────────────────────────
        w.write_all(MAGIC)?;
        w.write_all(&VERSION.to_le_bytes())?;
        w.write_all(&num_cols.to_le_bytes())?;
        w.write_all(&num_rows.to_le_bytes())?;

        // ── Column encoding (before the schema: the encoding decides a text column's dtype) ──
        // Use parallel encoding for massive write speedup on multi-core systems.
        use rayon::prelude::*;
        let encoded: Vec<(DType, (Compression, Vec<u8>))> = block.columns.par_iter()
            .map(|col| {
                let (dtype, comp, data) = encode_column(&col.data);
                (dtype, try_lz4(comp, data))
            })
            .collect();
        let dtypes: Vec<DType> = encoded.iter().map(|(d, _)| *d).collect();

        // ── Schema ────────────────────────────────────────────────────────
        for (ci, col) in block.columns.iter().enumerate() {
            let name_bytes = col.name.as_bytes();
            w.write_all(&(name_bytes.len() as u16).to_le_bytes())?;
            w.write_all(name_bytes)?;
            w.write_all(&[dtypes[ci] as u8])?;
        }

        // ── Column data ───────────────────────────────────────────────────
        for (_, (final_comp, final_data)) in encoded {
            w.write_all(&[final_comp as u8])?;
            w.write_all(&(final_data.len() as u64).to_le_bytes())?;
            w.write_all(&final_data)?;
        }

        if readable_mode != ReadableMode::None {
            // Append a plain-text trailer so the same .kore file stays self-describing
            // when opened in an editor, without changing the fast binary read path.
            let trailer = render_readable_trailer(block, readable_mode, readable_rows_from_env());
            let footer = format!(
                "{}{:020} mode={}\n",
                READABLE_FOOTER_PREFIX,
                trailer.len(),
                readable_mode_name(readable_mode),
            );
            w.write_all(trailer.as_bytes())?;
            w.write_all(footer.as_bytes())?;
        }
        Ok(())
    }

    /// Convenience: write to a file path.
    pub fn write_file(path: &std::path::Path, block: &DataBlock) -> io::Result<()> {
        let f = std::fs::File::create(path)?;
        let mut w = std::io::BufWriter::with_capacity(1024 * 1024, f); // 1MB buffer
        Self::write_to(&mut w, block)?;
        w.flush()
    }
}

fn readable_mode_from_env() -> ReadableMode {
    match env::var("KORE_READABLE_MODE") {
        Ok(v) if v.eq_ignore_ascii_case("none") => ReadableMode::None,
        Ok(v) if v.eq_ignore_ascii_case("full") => ReadableMode::Full,
        _ => ReadableMode::Preview,
    }
}

fn readable_rows_from_env() -> usize {
    env::var("KORE_READABLE_ROWS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(READABLE_PREVIEW_ROWS)
}

fn readable_mode_name(mode: ReadableMode) -> &'static str {
    match mode {
        ReadableMode::None => "none",
        ReadableMode::Preview => "preview",
        ReadableMode::Full => "full",
    }
}

fn render_readable_trailer(block: &DataBlock, mode: ReadableMode, preview_cap: usize) -> String {
    let preview_rows = match mode {
        ReadableMode::None => 0,
        ReadableMode::Preview => block.num_rows.min(preview_cap),
        ReadableMode::Full => block.num_rows,
    };
    let mut out = String::new();
    out.push_str(READABLE_TRAILER_BEGIN);
    out.push_str(&format!(
        "version={VERSION}\nrows={}\ncolumns={}\nmode={}\n",
        block.num_rows,
        block.columns.len(),
        readable_mode_name(mode),
    ));
    out.push_str("schema:\n");
    for col in &block.columns {
        out.push_str("  - ");
        out.push_str(&col.name);
        out.push_str(": ");
        out.push_str(dtype_name(&col.data));
        out.push('\n');
    }

    out.push_str("preview_csv:\n");
    for (idx, col) in block.columns.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push_str(&escape_csv_cell(&col.name));
    }
    out.push('\n');

    for row_idx in 0..preview_rows {
        for (col_idx, col) in block.columns.iter().enumerate() {
            if col_idx > 0 {
                out.push(',');
            }
            out.push_str(&escape_csv_cell(&format_cell(&col.data, row_idx)));
        }
        out.push('\n');
    }

    if mode == ReadableMode::Preview && block.num_rows > preview_rows {
        out.push_str(&format!("preview_rows={} of {}\n", preview_rows, block.num_rows));
    } else {
        out.push_str(&format!("preview_rows={} of {}\n", preview_rows, block.num_rows));
    }
    out.push_str(READABLE_TRAILER_END);
    out
}

fn dtype_name(data: &ColumnData) -> &'static str {
    match data {
        ColumnData::Int64(_) => "i64",
        ColumnData::Float64(_) => "f64",
        ColumnData::Bool(_) => "bool",
        ColumnData::Str(_) => "str",
        ColumnData::StrDict { .. } => "str_dict",
    }
}

fn format_cell(data: &ColumnData, row: usize) -> String {
    match data {
        ColumnData::Int64(values) => values.get(row).and_then(|v| *v).map(|v| v.to_string()).unwrap_or_else(|| "NULL".to_string()),
        ColumnData::Float64(values) => values.get(row).and_then(|v| *v).map(|v| v.to_string()).unwrap_or_else(|| "NULL".to_string()),
        ColumnData::Bool(values) => values.get(row).and_then(|v| *v).map(|v| v.to_string()).unwrap_or_else(|| "NULL".to_string()),
        ColumnData::Str(values) => values.get(row).and_then(|v| v.as_ref()).cloned().unwrap_or_else(|| "NULL".to_string()),
        ColumnData::StrDict { codes, dict } => match codes.get(row).copied() {
            Some(code) if code != u32::MAX => dict.get(code as usize).cloned().unwrap_or_else(|| "NULL".to_string()),
            _ => "NULL".to_string(),
        },
    }
}

fn escape_csv_cell(value: &str) -> String {
    if value.contains(',') || value.contains('"') || value.contains('\n') || value.contains('\r') {
        let escaped = value.replace('"', "\"\"");
        format!("\"{}\"", escaped)
    } else {
        value.to_string()
    }
}

/// Encoded column: (dtype written in the schema, compression, bytes).
fn encode_column(data: &ColumnData) -> (DType, Compression, Vec<u8>) {
    let dtype = match data {
        ColumnData::Str(v) => return encode_str(v),
        ColumnData::StrDict { codes, dict } => return encode_dict(codes, dict),
        ColumnData::Int64(_) => DType::I64,
        ColumnData::Float64(_) => DType::F64,
        ColumnData::Bool(_) => DType::Bool,
    };
    let (c, b) = encode_fixed(data);
    (dtype, c, b)
}

/// Dictionary column: the original u8 block when it fits (byte-identical to before), else the existing plain
/// text encoding (dtype Str; reads back as plain text, same values). No new on-disk dtype (docs/TEXT_MEM.md).
fn encode_dict(codes: &[u32], dict: &[String]) -> (DType, Compression, Vec<u8>) {
    if compress::strdict_fits_v1(dict) {
        (DType::StrDict, Compression::Raw, compress::encode_strdict(codes, dict))
    } else {
        (DType::Str, Compression::Raw, compress::encode_strdict_as_strs(codes, dict))
    }
}

/// Plain text column. With more than 1000 rows and at most 254 distinct values it is written as a dictionary
/// block, declared StrDict, so it reads back as a dictionary column with the same values. (Before
/// docs/TEXT_STORAGE.md that block was declared Str and read back empty; the reader now recovers such files.)
fn encode_str(v: &[Option<String>]) -> (DType, Compression, Vec<u8>) {
    if v.len() > 1000 {
        let mut dict = Vec::new();
        let mut codes: Vec<u32> = Vec::with_capacity(v.len());
        let mut map = std::collections::HashMap::new();
        let mut ok = true;
        for opt_s in v {
            if let Some(s) = opt_s {
                if let Some(&code) = map.get(s.as_str()) {
                    codes.push(code);
                } else {
                    if dict.len() >= 254 { ok = false; break; }
                    let code = dict.len() as u32;
                    map.insert(s.as_str(), code);
                    dict.push(s.clone());
                    codes.push(code);
                }
            } else {
                codes.push(kore_core::DICT_NULL);
            }
        }
        if ok && compress::strdict_fits_v1(&dict) {
            return (DType::StrDict, Compression::Raw, compress::encode_strdict(&codes, &dict));
        }
    }
    (DType::Str, Compression::Raw, compress::encode_strs(v))
}

fn encode_fixed(data: &ColumnData) -> (Compression, Vec<u8>) {
    match data {
        ColumnData::Int64(v) => {
            let is_sorted = v.windows(2).all(|w| match (w[0], w[1]) {
                (Some(a), Some(b)) => a <= b,
                _ => true,
            });
            if is_sorted {
                (Compression::Delta, compress::delta_encode_i64(v))
            } else {
                (Compression::Rle, compress::rle_encode_i64(v))
            }
        }
        // Float64: try dictionary first (huge win for low-cardinality, e.g. l_discount).
        // Fall back to NaN-sentinel (8 bytes/el) which is still better than raw (9 bytes/el).
        ColumnData::Float64(v) => {
            if let Some(dict_bytes) = compress::dict_encode_f64(v) {
                (Compression::Dict, dict_bytes)
            } else {
                (Compression::NanRaw, compress::nan_encode_f64(v))
            }
        }
        ColumnData::Bool(v)    => (Compression::Raw, compress::raw_encode_bool(v)),
        // text columns are encoded by encode_str / encode_dict
        _ => (Compression::Raw, Vec::new()),
    }
}
