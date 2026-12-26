//! Canonical `.kore` files (docs/spec/KORE-FORMAT.md):
//!
//! ```text
//! "KORE2 offset=DDDDDDDDDD\n"        24 bytes, DDDDDDDDDD = absolute offset of the payload
//! header text                         UTF-8 lines, each ending in "\n"; "# Layout: kore-3" is the dispatch key
//! "\x00KORE_V3\x00"                   9-byte marker, ends exactly at the payload offset
//! payload                             a kore-store version-3 container (kore_store::v3), to end of file
//! ```
//!
//! `write` is the default writer. `read` reads canonical files and every layout older code wrote
//! (raw v2-v6, row groups, version logs, Python `native-1` envelopes) and refuses everything else
//! loudly: unknown layouts, Python-only header dialects, layout/payload mismatches, and files of the
//! deprecated standalone crate. The older writers stay available explicitly in [`legacy`].

pub mod digest;
pub mod header;

use std::borrow::Cow;
use kore_core::{Column, ColumnData, DataBlock, KoreError};
use crate::{v3, KoreReader, WriteOptions};

pub use header::MAX_PREVIEW_ROWS;

fn bad(m: impl Into<String>) -> KoreError { KoreError::InvalidArgument(m.into()) }

/// The layout name of the canonical file.
pub const LAYOUT_KORE3: &str = "kore-3";
/// Layout names this reader dispatches on (in envelopes).
pub const KNOWN_LAYOUTS: &[&str] = &["kore-3", "native-1", "kore-4", "kore-5", "kore-6"];
/// Ends the header; the payload starts right after it.
pub const MARKER: &[u8; 9] = b"\x00KORE_V3\x00";
pub const OFFSET_PREFIX: &[u8; 13] = b"KORE2 offset=";
/// `"KORE2 offset="` + 10 digits + `"\n"`.
pub const OFFSET_LINE_LEN: usize = 24;
const MAX_OFFSET: u64 = 9_999_999_999;

/// Options of the canonical writer. The default writes no preview rows, no `# Created:` line (so the
/// output is a pure function of the table) and lets every column choose its codec.
#[derive(Debug, Clone)]
pub struct CanonicalOptions {
    /// Plaintext preview rows in the header: 0 (default) = none; capped at `MAX_PREVIEW_ROWS`.
    pub preview_rows: usize,
    /// `YYYY-MM-DDTHH:MM:SSZ` for a `# Created:` line (see `created_now`), or None for no line.
    pub created: Option<String>,
    /// Per-column codecs of the payload (`WriteOptions::auto()` by default).
    pub codecs: WriteOptions,
}

impl Default for CanonicalOptions {
    fn default() -> Self { CanonicalOptions { preview_rows: 0, created: None, codecs: WriteOptions::auto() } }
}

impl CanonicalOptions {
    pub fn with_preview(mut self, rows: usize) -> Self { self.preview_rows = rows; self }
    pub fn with_created(mut self, created: impl Into<String>) -> Self { self.created = Some(created.into()); self }
    pub fn with_codecs(mut self, codecs: WriteOptions) -> Self { self.codecs = codecs; self }
}

/// Current UTC time as `YYYY-MM-DDTHH:MM:SSZ`.
pub fn created_now() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // civil_from_days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// Canonical files carry dtypes 1-4 only: dictionary-held string columns are written as `Str`
/// (the payload's `Dict` transform keeps them compact). Same values either way.
pub fn canonical_block(block: &DataBlock) -> Cow<'_, DataBlock> {
    if !block.columns.iter().any(|c| matches!(c.data, ColumnData::StrDict { .. })) { return Cow::Borrowed(block); }
    let columns = block.columns.iter().map(|c| match &c.data {
        ColumnData::StrDict { .. } => Column { name: c.name.clone(), data: ColumnData::Str(c.data.dict_to_str_vec()) },
        _ => c.clone(),
    }).collect();
    Cow::Owned(DataBlock { columns, num_rows: block.num_rows })
}

/// Most rows one kore-3 file holds (the kore-store v3 reader limit); larger tables are split.
pub const MAX_ROWS: usize = 1 << 28;

fn check_rows(block: &DataBlock) -> Result<(), KoreError> {
    if block.num_rows > MAX_ROWS {
        return Err(bad(format!("a kore-3 file holds at most {MAX_ROWS} rows ({} given): split the table", block.num_rows)));
    }
    Ok(())
}

/// Wrap a header text (every line ending in `\n`) and a payload into an envelope.
pub fn envelope(header_text: &str, payload: &[u8]) -> Result<Vec<u8>, KoreError> {
    let offset = (OFFSET_LINE_LEN + header_text.len() + MARKER.len()) as u64;
    if offset > MAX_OFFSET { return Err(bad("envelope header too large")); }
    let mut out = Vec::with_capacity(offset as usize + payload.len());
    out.extend_from_slice(format!("KORE2 offset={offset:010}\n").as_bytes());
    out.extend_from_slice(header_text.as_bytes());
    out.extend_from_slice(MARKER);
    out.extend_from_slice(payload);
    Ok(out)
}

/// The canonical file: envelope + kore-3 payload. This is the default writer.
pub fn write(block: &DataBlock, opts: &CanonicalOptions) -> Result<Vec<u8>, KoreError> {
    check_rows(block)?;
    let block = canonical_block(block);
    let payload = v3::write(&block, &opts.codecs)?;
    let text = header::build(&block, opts.preview_rows, opts.created.as_deref())?;
    envelope(&text, &payload)
}

/// A raw canonical payload (kore-3 container without the envelope), for machine pipelines.
pub fn write_raw(block: &DataBlock, codecs: &WriteOptions) -> Result<Vec<u8>, KoreError> {
    check_rows(block)?;
    v3::write(&canonical_block(block), codecs)
}

pub fn write_file(path: &std::path::Path, block: &DataBlock, opts: &CanonicalOptions) -> Result<(), KoreError> {
    let bytes = write(block, opts)?;
    std::fs::write(path, bytes).map_err(|e| bad(format!("{}: {e}", path.display())))
}

/// Fast canonical writer: envelope + kore-3 with `WriteOptions::packed()`. Files may use the bit-packed
/// transforms 7-9 (spec 6.3), which readers without them refuse; `write_table_compat` avoids them.
/// For a preview or a creation line use `write` with `CanonicalOptions::with_codecs(WriteOptions::packed())`.
pub fn write_table(block: &DataBlock) -> Result<Vec<u8>, KoreError> {
    write(block, &CanonicalOptions::default().with_codecs(WriteOptions::packed()))
}

/// Fast canonical writer with transforms 0-4 only (`WriteOptions::fast()`): every kore-3 reader reads it.
pub fn write_table_compat(block: &DataBlock) -> Result<Vec<u8>, KoreError> {
    write(block, &CanonicalOptions::default().with_codecs(WriteOptions::fast()))
}

/// The columns of `write_table` (`compat` false) or `write_table_compat` one by one: encode them with
/// `encode_table_parts` / `encode_str_part` in any order and on any thread, then `table_head` followed by the
/// payloads is exactly the file those functions write.
pub fn encode_table_parts(block: &DataBlock, compat: bool) -> Result<Vec<v3::Part>, KoreError> {
    check_rows(block)?;
    v3::encode_parts(&canonical_block(block), &if compat { WriteOptions::fast() } else { WriteOptions::packed() })
}

/// A string column given as borrowed rows.
pub fn encode_str_part(name: &str, rows: &crate::strrows::StrView<'_>, compat: bool) -> Result<v3::Part, KoreError> {
    v3::Part::new(name, crate::DType::Str, crate::codec::encode_str_view(rows, !compat)?)
}

/// Everything of the file before the first payload.
pub fn table_head(parts: &[&v3::Part], num_rows: usize) -> Result<Vec<u8>, KoreError> {
    let columns = parts.iter().map(|p| Ok(Column { name: p.name.clone(), data: match p.dtype {
        crate::DType::I64 => ColumnData::Int64(vec![]),
        crate::DType::F64 => ColumnData::Float64(vec![]),
        crate::DType::Bool => ColumnData::Bool(vec![]),
        crate::DType::Str => ColumnData::Str(vec![]),
        _ => return Err(bad("column type not stored by the canonical writer")),
    } })).collect::<Result<Vec<_>, KoreError>>()?;
    let shape = DataBlock { columns, num_rows };
    check_rows(&shape)?;
    envelope(&header::build(&shape, 0, None)?, &v3::head(parts, num_rows)) // no preview: the header never looks at a row
}

/// Read any supported file: all columns (`None`) or the named ones, in that order.
pub fn read_table(data: &[u8], columns: Option<&[&str]>) -> Result<DataBlock, KoreError> { read_opt(data, columns) }

/// The pre-canonical writers, kept for callers that need the older layouts on purpose.
pub mod legacy {
    pub use crate::KoreWriter;
    /// Raw kore-store version 2 (what `KoreWriter::to_bytes` and the FFI wrote before kore-3).
    pub fn write_v2(block: &kore_core::DataBlock) -> Vec<u8> { crate::KoreWriter::to_bytes(block) }
}

/// A parsed envelope.
#[derive(Debug, Clone, Copy)]
pub struct Envelope<'a> {
    /// Value of the single `# Layout:` line, None when the header has none (pre-canonical dialect).
    pub layout: Option<&'a str>,
    /// Header text (between the offset line and the marker).
    pub header: &'a str,
    pub payload: &'a [u8],
}

/// Parse the envelope of `data`. `Ok(None)` when `data` does not start with `KORE2` (a raw file).
pub fn parse_envelope(data: &[u8]) -> Result<Option<Envelope<'_>>, KoreError> {
    if !data.starts_with(b"KORE2") { return Ok(None); }
    if data.len() < OFFSET_LINE_LEN || &data[..13] != OFFSET_PREFIX || data[23] != b'\n'
        || !data[13..23].iter().all(|b| b.is_ascii_digit()) {
        return Err(bad("malformed KORE2 envelope: the first line must be 'KORE2 offset=' + 10 digits"));
    }
    let off = std::str::from_utf8(&data[13..23]).unwrap().parse::<u64>().unwrap();
    if off < (OFFSET_LINE_LEN + MARKER.len()) as u64 || off > data.len() as u64 {
        return Err(bad(format!("KORE2 envelope offset {off} is outside the file ({} bytes): truncated or corrupt", data.len())));
    }
    let off = off as usize;
    if &data[off - MARKER.len()..off] != MARKER {
        return Err(bad("KORE2 envelope marker missing at the payload offset: truncated or corrupt"));
    }
    let header = std::str::from_utf8(&data[OFFSET_LINE_LEN..off - MARKER.len()])
        .map_err(|_| bad("KORE2 envelope header is not valid UTF-8"))?;
    let mut layout = None;
    for line in header.split('\n') {
        if let Some(v) = line.strip_prefix("# Layout: ") {
            if layout.is_some() { return Err(bad("KORE2 envelope has more than one '# Layout:' line")); }
            layout = Some(v);
        }
    }
    Ok(Some(Envelope { layout, header, payload: &data[off..] }))
}

/// What a byte string is (dispatch result of `read`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileKind {
    /// Envelope with `# Layout: <name>`.
    Envelope(String),
    /// Envelope without a `# Layout:` line (Python `legacy` dialect).
    LegacyEnvelope,
    /// Raw `KORE` container of this version (2 = pre-canonical default, 3 = raw canonical payload).
    Raw(u16),
    RowGroups,
    VersionLog,
    Encrypted,
    KeyIndex,
}

impl FileKind {
    pub fn name(&self) -> String {
        match self {
            FileKind::Envelope(l) => l.clone(),
            FileKind::LegacyEnvelope => "legacy".into(),
            FileKind::Raw(v) => format!("raw-v{v}"),
            FileKind::RowGroups => "row-groups".into(),
            FileKind::VersionLog => "version-log".into(),
            FileKind::Encrypted => "encrypted".into(),
            FileKind::KeyIndex => "key-index".into(),
        }
    }
}

pub fn detect(data: &[u8]) -> Result<FileKind, KoreError> {
    if let Some(env) = parse_envelope(data)? {
        return Ok(env.layout.map_or(FileKind::LegacyEnvelope, |l| FileKind::Envelope(l.to_string())));
    }
    if data.len() >= 4 {
        match &data[..4] {
            b"KRGP" => return Ok(FileKind::RowGroups),
            b"KVLG" => return Ok(FileKind::VersionLog),
            b"KENC" => return Ok(FileKind::Encrypted),
            b"KIDX" => return Ok(FileKind::KeyIndex),
            b"KORE" if data.len() >= 6 => return Ok(FileKind::Raw(u16::from_le_bytes([data[4], data[5]]))),
            _ => {}
        }
    }
    Err(bad("not a KORE file (unknown magic)"))
}

fn payload_version(p: &[u8]) -> Option<u16> {
    (p.len() >= 6 && &p[..4] == b"KORE").then(|| u16::from_le_bytes([p[4], p[5]]))
}

/// Names, dtype codes and row count from a kore-3 directory (call after `v3::read` authenticated it).
fn v3_directory(p: &[u8]) -> Result<(u64, Vec<(String, u8)>), KoreError> {
    let get = |a: usize, n: usize| p.get(a..a + n).ok_or_else(|| bad("truncated kore-3 directory"));
    let ncols = u32::from_le_bytes(get(6, 4)?.try_into().unwrap()) as usize;
    let rows = u64::from_le_bytes(get(10, 8)?.try_into().unwrap());
    let mut pos = 18;
    let mut out = Vec::new();
    for _ in 0..ncols {
        let nl = u16::from_le_bytes(get(pos, 2)?.try_into().unwrap()) as usize;
        let name = String::from_utf8(get(pos + 2, nl)?.to_vec()).map_err(|_| bad("bad column name"))?;
        let dtype = get(pos + 2 + nl, 1)?[0];
        out.push((name, dtype));
        pos += 2 + nl + 3 + 8 + 4;
    }
    Ok((rows, out))
}

fn verify_header(text: &str, payload: &[u8]) -> Result<(), KoreError> {
    let d = header::parse_kore3(text)?;
    let (rows, dir) = v3_directory(payload)?;
    let mismatch = |what: &str| bad(format!("kore-3 header disagrees with the payload ({what}): corrupt or edited file"));
    if d.rows != rows { return Err(mismatch("row count")); }
    if d.columns != dir.len() || d.schema.len() != dir.len() { return Err(mismatch("column count")); }
    for ((hn, ht), (pn, pt)) in d.schema.iter().zip(&dir) {
        let pt = match pt { 1 => "I64", 2 => "F64", 3 => "BOOL", 4 | 5 => "STR", _ => "?" };
        if hn != pn || ht != pt { return Err(mismatch(&format!("column '{pn}'"))); }
    }
    Ok(())
}

fn python_only(dialect: &str) -> KoreError {
    bad(format!("'{dialect}' is a Python-only .kore dialect (part of the table lives in the text header); \
                 read it with the Python kore-fileformat read_file, or rewrite it as kore-3"))
}

fn read_raw(data: &[u8], wanted: Option<&[&str]>) -> Result<DataBlock, KoreError> {
    let r = match wanted { None => KoreReader::from_bytes(data), Some(w) => KoreReader::from_bytes_columns(data, w) };
    match r {
        // the deprecated standalone crate writes "KORE" + version as u32 2 (bytes 02 00 00 00) and
        // nothing else marks it; the v2 parser refuses its body, name the likely cause
        Err(e) if data.len() >= 8 && &data[..8] == b"KORE\x02\x00\x00\x00" => Err(bad(format!(
            "{e} (this looks like a file of the deprecated standalone crate, a different format under the same \
             magic; it cannot be read as .kore)"))),
        r => r,
    }
}

fn read_opt(data: &[u8], wanted: Option<&[&str]>) -> Result<DataBlock, KoreError> {
    let Some(env) = parse_envelope(data)? else {
        detect(data)?;
        return read_raw(data, wanted);
    };
    let layout = env.layout.ok_or_else(|| python_only("legacy"))?;
    let pv = payload_version(env.payload);
    match layout {
        "kore-3" => {
            if pv != Some(3) {
                return Err(bad(format!("layout kore-3 but the payload is not a version-3 container ({})",
                    pv.map_or("no KORE magic".to_string(), |v| format!("version {v}")))));
            }
            let block = v3::read(env.payload, wanted)?;
            verify_header(env.header, env.payload)?;
            Ok(block)
        }
        "native-1" => {
            if !(pv == Some(2) || env.payload.starts_with(b"KRGP")) {
                return Err(bad("layout native-1 but the payload is neither a version-2 container nor row groups"));
            }
            read_raw(env.payload, wanted)
        }
        "kore-4" | "kore-5" | "kore-6" => {
            let want: u16 = layout[5..].parse().unwrap();
            if pv != Some(want) { return Err(bad(format!("layout {layout} but the payload is not a version-{want} container"))); }
            read_raw(env.payload, wanted)
        }
        "python-1" => Err(python_only("python-1")),
        other => Err(bad(format!("unsupported .kore layout '{other}': this reader knows {} \
                                  (file written by a newer or foreign writer)", KNOWN_LAYOUTS.join(", ")))),
    }
}

/// Read any supported file (see the module docs).
pub fn read(data: &[u8]) -> Result<DataBlock, KoreError> { read_opt(data, None) }

/// Read only `columns` (in that order).
pub fn read_columns(data: &[u8], columns: &[&str]) -> Result<DataBlock, KoreError> { read_opt(data, Some(columns)) }

/// Read a `KENC` (AES-256-GCM) file.
pub fn read_encrypted(data: &[u8], password: &[u8]) -> Result<DataBlock, KoreError> {
    KoreReader::from_bytes_decrypt(data, password)
}

pub fn read_file(path: &std::path::Path) -> Result<DataBlock, KoreError> {
    let data = std::fs::read(path).map_err(|e| bad(format!("{}: {e}", path.display())))?;
    read(&data)
}
