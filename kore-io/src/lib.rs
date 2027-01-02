//! KORE Layer 28 — File I/O
//!
//! Read/write DataBlock from/to CSV, NDJSON, and the native .kore format.
//!
//! # Examples
//! ```no_run
//! use kore_io::{CsvReader, CsvWriter, NdJsonReader};
//!
//! let block = CsvReader::new("sales.csv").read().unwrap();
//! CsvWriter::write_file(&block, "output.csv").unwrap();
//!
//! let block2 = NdJsonReader::new("events.ndjson").read().unwrap();
//! ```

use kore_core::{Column, ColumnData, DataBlock, KoreError};
use rayon::prelude::*;
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

// ── Error type ────────────────────────────────────────────────────────────────

#[derive(Debug, thiserror::Error)]
pub enum IoError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("Parse error: {0}")]
    Parse(String),
    #[error("KORE engine error: {0}")]
    Kore(#[from] KoreError),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

// ── Type inference ────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub enum InferredType {
    Int64,
    Float64,
    Bool,
    Str,
}

/// True for values like "01", "007", "-01", "00.5": a leading zero followed by
/// another digit. Such values are codes (zip, product, state codes), and
/// parsing them as numbers would lose the zeros. "0" and "0.5" are not codes.
fn has_leading_zero(s: &str) -> bool {
    let t = s.strip_prefix('+').or_else(|| s.strip_prefix('-')).unwrap_or(s);
    let b = t.as_bytes();
    b.len() > 1 && b[0] == b'0' && b[1].is_ascii_digit()
}

/// Reference type rule over collected samples. The reader uses the
/// equivalent single-pass `ColText::infer`; this stays as the test oracle.
#[cfg(test)]
fn infer_type(samples: &[&str]) -> InferredType {
    let non_empty: Vec<&str> = samples.iter().copied().filter(|s| !s.is_empty()).collect();
    if non_empty.is_empty() {
        return InferredType::Str;
    }
    if non_empty.iter().any(|s| has_leading_zero(s)) {
        return InferredType::Str;
    }

    if non_empty.iter().all(|s| s.parse::<i64>().is_ok()) {
        return InferredType::Int64;
    }
    if non_empty.iter().all(|s| s.parse::<f64>().is_ok()) {
        return InferredType::Float64;
    }

    let bool_vals = ["true", "false", "1", "0", "yes", "no", "t", "f"];
    if non_empty.iter().all(|s| bool_vals.contains(&s.to_lowercase().as_str())) {
        return InferredType::Bool;
    }
    InferredType::Str
}

fn parse_bool(s: &str) -> Option<bool> {
    match s.to_lowercase().as_str() {
        "true" | "1" | "yes" | "t" => Some(true),
        "false" | "0" | "no" | "f" => Some(false),
        _ => None,
    }
}

// ── CSV Reader ────────────────────────────────────────────────────────────────

/// A row whose field count differs from the header (or that ends inside quotes).
#[derive(Debug, Clone, PartialEq)]
pub struct MalformedRow {
    /// 1-based data row (not counting the header).
    pub row: usize,
    /// 1-based physical line where the row starts.
    pub line: u64,
    pub fields: usize,
    pub expected: usize,
    pub unterminated_quote: bool,
}

/// What a CSV load saw besides the data.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CsvReport {
    pub rows: usize,
    /// Rows with too few fields (padded with NULL) plus rows with too many
    /// (extra fields dropped) plus rows cut off by EOF inside quotes.
    pub malformed_rows: usize,
    pub short_rows: usize,
    pub long_rows: usize,
    pub first_malformed: Option<MalformedRow>,
}

pub struct CsvReader {
    path: PathBuf,
    delimiter: u8,
    has_header: bool,
    sample_rows: usize, // rows to sample for type inference
    strict: bool,
    dict_pct: usize, // dictionary rule: distinct values at most this percent of the rows
}

impl CsvReader {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            delimiter: b',',
            has_header: true,
            sample_rows: 1000,
            strict: false,
            dict_pct: kore_core::dict::DICT_MAX_PERCENT,
        }
    }

    pub fn delimiter(mut self, d: u8) -> Self {
        self.delimiter = d;
        self
    }
    pub fn no_header(mut self) -> Self {
        self.has_header = false;
        self
    }
    /// Strict mode: a row with the wrong number of fields (or EOF inside
    /// quotes) is an error. Default (false): short rows are padded with NULL,
    /// extra fields are dropped, and the rows are counted in `CsvReport`.
    pub fn strict(mut self, on: bool) -> Self {
        self.strict = on;
        self
    }
    /// Dictionary rule for text columns (docs/TEXT_STORAGE.md): a text column of at least 65,536 rows is
    /// stored as `StrDict` when its distinct values are at most `pct` percent of its rows. Default 50;
    /// 0 keeps every text column plain `Str`.
    pub fn dict_max_percent(mut self, pct: usize) -> Self {
        self.dict_pct = pct;
        self
    }

    pub fn read(&self) -> Result<DataBlock, IoError> {
        self.read_with_report().map(|(b, _)| b)
    }

    /// Like `read`, plus the report (malformed-row count).
    pub fn read_with_report(&self) -> Result<(DataBlock, CsvReport), IoError> {
        let file = File::open(&self.path)?;
        self.read_from(BufReader::new(file))
    }

    /// Parse CSV held in memory (e.g. an object fetched from S3) with the
    /// default options (comma, header row). Same parsing as `read()`.
    pub fn from_bytes(data: &[u8]) -> Result<DataBlock, IoError> {
        Self::new(PathBuf::new()).read_bytes(data)
    }

    /// Parse CSV held in memory using this reader's options (delimiter,
    /// header). The path given to `new` is not used.
    pub fn read_bytes(&self, data: &[u8]) -> Result<DataBlock, IoError> {
        self.read_from(data).map(|(b, _)| b)
    }

    /// Like `read_bytes`, plus the report.
    pub fn read_bytes_with_report(&self, data: &[u8]) -> Result<(DataBlock, CsvReport), IoError> {
        self.read_from(data)
    }

    /// Count (or, in strict mode, reject) a record whose shape is wrong.
    fn check_record(&self, rec: &Record, row: usize, n_cols: usize, report: &mut CsvReport) -> Result<(), IoError> {
        let nf = rec.fields.len();
        if nf == n_cols && !rec.unterminated_quote {
            return Ok(());
        }
        let bad = MalformedRow {
            row,
            line: rec.line,
            fields: nf,
            expected: n_cols,
            unterminated_quote: rec.unterminated_quote,
        };
        if self.strict {
            return Err(IoError::Parse(if bad.unterminated_quote {
                format!("CSV row {row} (line {}): input ends inside a quoted field", bad.line)
            } else {
                format!("CSV row {row} (line {}): {nf} fields, expected {n_cols}", bad.line)
            }));
        }
        report.malformed_rows += 1;
        if nf < n_cols {
            report.short_rows += 1;
        } else if nf > n_cols {
            report.long_rows += 1;
        }
        if report.first_malformed.is_none() {
            report.first_malformed = Some(bad);
        }
        Ok(())
    }

    fn read_from<R: BufRead>(&self, reader: R) -> Result<(DataBlock, CsvReport), IoError> {
        let mut parser = RecordParser::new(reader, self.delimiter);
        let mut rec = Record::default();
        let mut report = CsvReport::default();

        // Headers (or the first data row when there is no header)
        if !parser.next_record(&mut rec)? {
            return Ok((DataBlock::empty(), report));
        }
        let headers: Vec<String> =
            if self.has_header { rec.strings()? } else { (0..rec.fields.len()).map(|i| format!("col{i}")).collect() };
        let n_cols = headers.len();
        let mut cols: Vec<ColBuf> = (0..n_cols).map(|_| ColBuf::default()).collect();
        let mut n_rows = 0usize;
        if !self.has_header {
            if rec.unterminated_quote {
                self.check_record(&rec, 1, n_cols, &mut report)?;
            }
            push_record(&mut cols, &rec)?;
            n_rows += 1;
        }

        // Parse all rows straight into per-column byte buffers.
        while parser.next_record(&mut rec)? {
            self.check_record(&rec, n_rows + 1, n_cols, &mut report)?;
            push_record(&mut cols, &rec)?;
            n_rows += 1;
        }
        report.rows = n_rows;

        // Build typed columns, one column per task.
        let sample_n = self.sample_rows.min(n_rows);
        let built: Vec<Result<ColumnData, IoError>> =
            cols.into_par_iter().map(|c| c.build(sample_n, self.dict_pct)).collect();
        let mut columns: Vec<Column> = Vec::with_capacity(n_cols);
        for (name, data) in headers.into_iter().zip(built) {
            columns.push(Column { name, data: data? });
        }
        Ok((DataBlock { columns, num_rows: n_rows }, report))
    }
}

/// Append one record's fields to the column buffers: a short record is
/// padded with empty (NULL) fields, extra fields are dropped.
fn push_record(cols: &mut [ColBuf], rec: &Record) -> Result<(), IoError> {
    let nf = rec.fields.len();
    for (ci, c) in cols.iter_mut().enumerate() {
        if ci < nf {
            c.bytes.extend_from_slice(rec.field(ci));
        }
        let end = u32::try_from(c.bytes.len())
            .map_err(|_| IoError::Parse("CSV column with more than 4 GiB of text is not supported".into()))?;
        c.ends.push(end);
    }
    Ok(())
}

/// One column's raw field text: all fields back to back, and each end offset.
#[derive(Default)]
struct ColBuf {
    bytes: Vec<u8>,
    ends: Vec<u32>,
}

/// Raw text of a column that passed UTF-8 validation.
struct ColText<'a> {
    s: &'a str,
    ends: &'a [u32],
}

impl<'a> ColText<'a> {
    #[inline]
    fn get(&self, i: usize) -> &'a str {
        let a = if i == 0 { 0 } else { self.ends[i - 1] as usize };
        // Field boundaries sit next to ASCII bytes (delimiter, quote, LF) or
        // whole trimmed chars, so they are char boundaries.
        &self.s[a..self.ends[i] as usize]
    }

    fn len(&self) -> usize {
        self.ends.len()
    }

    /// Same answer as `infer_type` over rows `0..n`, without collecting.
    fn infer(&self, n: usize) -> InferredType {
        let (mut any, mut int_ok, mut float_ok, mut bool_ok) = (false, true, true, true);
        for i in 0..n {
            let v = self.get(i);
            if v.is_empty() {
                continue;
            }
            any = true;
            if has_leading_zero(v) {
                return InferredType::Str;
            }
            if int_ok && v.parse::<i64>().is_err() {
                int_ok = false;
            }
            // An i64 always parses as f64, so floats only need checking once
            // the column is known not to be all-integer.
            if !int_ok && float_ok && v.parse::<f64>().is_err() {
                float_ok = false;
            }
            if bool_ok && parse_bool(v).is_none() {
                bool_ok = false;
            }
            if !int_ok && !float_ok && !bool_ok {
                return InferredType::Str;
            }
        }
        if !any {
            InferredType::Str
        } else if int_ok {
            InferredType::Int64
        } else if float_ok {
            InferredType::Float64
        } else if bool_ok {
            InferredType::Bool
        } else {
            InferredType::Str
        }
    }

    /// Parse every row as i64. None if a value is not an integer or is a
    /// leading-zero code (then the column is not Int64).
    fn try_int(&self) -> Option<Vec<Option<i64>>> {
        let mut out = Vec::with_capacity(self.len());
        for i in 0..self.len() {
            let v = self.get(i);
            if v.is_empty() {
                out.push(None);
                continue;
            }
            if has_leading_zero(v) {
                return None;
            }
            out.push(Some(v.parse::<i64>().ok()?));
        }
        Some(out)
    }

    fn try_float(&self) -> Option<Vec<Option<f64>>> {
        let mut out = Vec::with_capacity(self.len());
        for i in 0..self.len() {
            let v = self.get(i);
            if v.is_empty() {
                out.push(None);
                continue;
            }
            if has_leading_zero(v) {
                return None;
            }
            out.push(Some(v.parse::<f64>().ok()?));
        }
        Some(out)
    }

    /// Text column; dictionary-encoded (u32 codes) when it has at least 65,536 rows and its distinct
    /// values are at most `dict_pct` percent of the rows (`kore_core::dict`, docs/TEXT_STORAGE.md).
    fn text(&self, dict_pct: usize) -> ColumnData {
        let n = self.len();
        let max = kore_core::dict::dict_max_distinct_pct(n, dict_pct);
        if let Some(d) = kore_core::dict::dict_encode(n, max, |i| {
            let v = self.get(i);
            if v.is_empty() {
                None
            } else {
                Some(v)
            }
        }) {
            return d;
        }
        ColumnData::Str(
            (0..n)
                .map(|i| {
                    let v = self.get(i);
                    if v.is_empty() {
                        None
                    } else {
                        Some(v.to_string())
                    }
                })
                .collect(),
        )
    }
}

impl ColBuf {
    /// Build the typed column. Type rule (unchanged): infer from the first
    /// `sample_n` rows; a non-text type must then hold for the whole column,
    /// otherwise the type is re-inferred over the whole column.
    fn build(self, sample_n: usize, dict_pct: usize) -> Result<ColumnData, IoError> {
        let s = std::str::from_utf8(&self.bytes).map_err(|_| {
            IoError::Io(io::Error::new(io::ErrorKind::InvalidData, "stream did not contain valid UTF-8"))
        })?;
        let t = ColText { s, ends: &self.ends };
        let n = t.len();
        let mut typ = t.infer(sample_n);
        if typ == InferredType::Int64 {
            match t.try_int() {
                Some(v) => return Ok(ColumnData::Int64(v)),
                None => typ = t.infer(n),
            }
        } else if typ == InferredType::Float64 {
            match t.try_float() {
                Some(v) => return Ok(ColumnData::Float64(v)),
                None => typ = t.infer(n),
            }
        } else if typ == InferredType::Bool && sample_n < n {
            typ = t.infer(n);
        }
        Ok(match typ {
            InferredType::Int64 => ColumnData::Int64((0..n).map(|i| t.get(i).parse::<i64>().ok()).collect()),
            InferredType::Float64 => ColumnData::Float64((0..n).map(|i| t.get(i).parse::<f64>().ok()).collect()),
            InferredType::Bool => ColumnData::Bool((0..n).map(|i| parse_bool(t.get(i))).collect()),
            InferredType::Str => t.text(dict_pct),
        })
    }
}

// ── RFC 4180 record parser ────────────────────────────────────────────────────

/// One CSV record: the unescaped bytes of all fields, and each field's range.
#[derive(Default)]
struct Record {
    buf: Vec<u8>,
    fields: Vec<(usize, usize)>,
    /// The input ended inside a quoted field.
    unterminated_quote: bool,
    /// 1-based physical line where the record starts.
    line: u64,
}

impl Record {
    fn field(&self, i: usize) -> &[u8] {
        let (a, b) = self.fields[i];
        &self.buf[a..b]
    }

    fn strings(&self) -> Result<Vec<String>, IoError> {
        (0..self.fields.len())
            .map(|i| String::from_utf8(self.field(i).to_vec()).map_err(|_| self.utf8_error()))
            .collect()
    }

    fn utf8_error(&self) -> IoError {
        IoError::Io(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("stream did not contain valid UTF-8 (record at line {})", self.line),
        ))
    }
}

#[derive(Clone, Copy, PartialEq)]
enum PState {
    /// At the start of a field: leading spaces, tabs and CRs are skipped.
    Start,
    /// Inside an unquoted field (or text after a closing quote).
    Unquoted,
    /// Inside a quoted field.
    Quoted,
    /// A quote inside a quoted field: either `""` (escape) or the closing quote.
    QuoteInQuoted,
    /// After the closing quote: whitespace is ignored until the delimiter.
    AfterQuoted,
}

/// Streaming RFC 4180 splitter over any `BufRead`. A field may be quoted with
/// `"`; inside quotes the delimiter and line breaks are data and `""` is one
/// quote. Records end at LF (a CR before it is dropped by the trim). Unquoted
/// fields are trimmed as the old reader did; quoted fields are kept exactly.
/// Lenient on bad input: a quote inside an unquoted field is data, text after
/// a closing quote is appended, and EOF inside quotes ends the record (flagged
/// in `Record::unterminated_quote`).
struct RecordParser<R> {
    reader: R,
    delim: u8,
    line: u64,
    started: bool,
}

impl<R: BufRead> RecordParser<R> {
    fn new(reader: R, delim: u8) -> Self {
        Self { reader, delim, line: 1, started: false }
    }

    #[inline]
    fn end_field(rec: &mut Record, start: usize, quoted: bool) {
        let end = rec.buf.len();
        let r = if quoted { (start, end) } else { trim_range(&rec.buf, start, end) };
        rec.fields.push(r);
    }

    /// Read the next record into `rec`. Returns false at end of input.
    fn next_record(&mut self, rec: &mut Record) -> Result<bool, IoError> {
        rec.buf.clear();
        rec.fields.clear();
        rec.unterminated_quote = false;
        rec.line = self.line;
        let d = self.delim;
        let mut state = PState::Start;
        let mut fstart = 0usize;
        let mut quoted = false;
        let mut any = false; // saw at least one byte of this record
        loop {
            let chunk = match self.reader.fill_buf() {
                Ok(c) => c,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            };
            let n = chunk.len();
            if n == 0 {
                if !any {
                    return Ok(false);
                }
                if state == PState::Quoted {
                    rec.unterminated_quote = true;
                }
                Self::end_field(rec, fstart, quoted);
                return Ok(true);
            }
            let mut i = 0usize;
            if !self.started {
                self.started = true;
                if chunk.starts_with(&[0xEF, 0xBB, 0xBF]) {
                    i = 3;
                } // UTF-8 BOM
            }
            if i < n {
                any = true;
            }
            while i < n {
                match state {
                    PState::Start => match chunk[i] {
                        b'"' => {
                            state = PState::Quoted;
                            quoted = true;
                            i += 1;
                        }
                        b' ' | b'\t' | b'\r' => i += 1,
                        _ => state = PState::Unquoted,
                    },
                    PState::Unquoted => {
                        // Copy the run up to the next delimiter or LF.
                        match chunk[i..].iter().position(|&c| c == d || c == b'\n') {
                            None => {
                                rec.buf.extend_from_slice(&chunk[i..]);
                                i = n;
                            }
                            Some(k) => {
                                rec.buf.extend_from_slice(&chunk[i..i + k]);
                                let c = chunk[i + k];
                                i += k + 1;
                                Self::end_field(rec, fstart, quoted);
                                quoted = false;
                                fstart = rec.buf.len();
                                state = PState::Start;
                                if c == b'\n' {
                                    self.line += 1;
                                    self.reader.consume(i);
                                    return Ok(true);
                                }
                            }
                        }
                    }
                    PState::Quoted => {
                        let q = chunk[i..].iter().position(|&c| c == b'"');
                        let k = q.unwrap_or(n - i);
                        let run = &chunk[i..i + k];
                        self.line += run.iter().filter(|&&c| c == b'\n').count() as u64;
                        rec.buf.extend_from_slice(run);
                        i += k;
                        if q.is_some() {
                            state = PState::QuoteInQuoted;
                            i += 1;
                        }
                    }
                    PState::QuoteInQuoted => {
                        if chunk[i] == b'"' {
                            rec.buf.push(b'"');
                            state = PState::Quoted;
                            i += 1;
                        } else {
                            state = PState::AfterQuoted;
                        }
                    }
                    PState::AfterQuoted => match chunk[i] {
                        b' ' | b'\t' | b'\r' => i += 1,
                        // Delimiter / LF end the field; other text is appended as is.
                        _ => state = PState::Unquoted,
                    },
                }
            }
            self.reader.consume(n);
        }
    }
}

/// ASCII bytes that `str::trim` removes.
#[inline]
fn is_ws(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

/// Trim the byte range `buf[a..b]` the way `str::trim` would.
#[inline]
fn trim_range(buf: &[u8], mut a: usize, mut b: usize) -> (usize, usize) {
    while a < b && is_ws(buf[a]) {
        a += 1;
    }
    while b > a && is_ws(buf[b - 1]) {
        b -= 1;
    }
    // A non-ASCII edge may be Unicode whitespace (e.g. U+00A0): use str::trim.
    if a < b && (buf[a] >= 0x80 || buf[b - 1] >= 0x80) {
        if let Ok(s) = std::str::from_utf8(&buf[a..b]) {
            let t = s.trim_start();
            a += s.len() - t.len();
            b = a + t.trim_end().len();
        }
    }
    (a, b)
}

// ── CSV Writer ────────────────────────────────────────────────────────────────

pub struct CsvWriter;

impl CsvWriter {
    pub fn write_file(block: &DataBlock, path: impl AsRef<Path>) -> io::Result<()> {
        let file = File::create(path)?;
        let mut w = BufWriter::new(file);
        w.write_all(Self::to_string(block).as_bytes())
    }

    pub fn to_string(block: &DataBlock) -> String {
        let mut out = String::new();
        // Header
        let headers: Vec<&str> = block.columns.iter().map(|c| c.name.as_str()).collect();
        out.push_str(&headers.join(","));
        out.push('\n');
        // Rows
        for i in 0..block.num_rows {
            let row: Vec<String> = block
                .columns
                .iter()
                .map(|c| match &c.data {
                    ColumnData::Int64(v) => v.get(i).and_then(|x| *x).map(|n| n.to_string()).unwrap_or_default(),
                    ColumnData::Float64(v) => v.get(i).and_then(|x| *x).map(|f| format!("{f}")).unwrap_or_default(),
                    ColumnData::Bool(v) => v.get(i).and_then(|x| *x).map(|b| b.to_string()).unwrap_or_default(),
                    ColumnData::Str(v) => v
                        .get(i)
                        .and_then(|x| x.as_deref())
                        .map(|s| if s.contains(',') { format!("\"{s}\"") } else { s.to_string() })
                        .unwrap_or_default(),
                    ColumnData::StrDict { codes, dict } => {
                        let c = codes.get(i).copied().unwrap_or(u32::MAX);
                        if c == u32::MAX {
                            String::new()
                        } else {
                            let s = dict.get(c as usize).map(|s| s.as_str()).unwrap_or("");
                            if s.contains(',') {
                                format!("\"{}\"", s)
                            } else {
                                s.to_string()
                            }
                        }
                    }
                })
                .collect();
            out.push_str(&row.join(","));
            out.push('\n');
        }
        out
    }
}

// ── NDJSON Reader ─────────────────────────────────────────────────────────────

pub struct NdJsonReader {
    path: PathBuf,
}

impl NdJsonReader {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn read(&self) -> Result<DataBlock, IoError> {
        let file = File::open(&self.path)?;
        let reader = BufReader::new(file);
        let records: Vec<serde_json::Value> = reader
            .lines()
            // A line that is not UTF-8 is skipped. Any other read error ends the load: it can repeat
            // on every call (a directory on Linux), so skipping it would loop forever.
            .filter_map(|l| match l {
                Err(e) if e.kind() == std::io::ErrorKind::InvalidData => None,
                other => Some(other),
            })
            .filter(|l| l.as_ref().map_or(true, |l| !l.trim().is_empty()))
            .map(|l| Ok(serde_json::from_str(&l?)?))
            .collect::<Result<_, IoError>>()?;

        if records.is_empty() {
            return Ok(DataBlock::empty());
        }

        // Collect all keys
        let keys: Vec<String> = {
            let seen = indexmap_like(&records);
            seen
        };

        let n = records.len();
        let mut columns: Vec<Column> = Vec::new();

        for key in &keys {
            let vals: Vec<&serde_json::Value> =
                records.iter().map(|r| r.get(key).unwrap_or(&serde_json::Value::Null)).collect();

            // Infer type from first non-null
            let first_non_null = vals.iter().find(|v| !v.is_null());

            let data = match first_non_null {
                Some(serde_json::Value::Bool(_)) => ColumnData::Bool(vals.iter().map(|v| v.as_bool()).collect()),
                Some(serde_json::Value::Number(n)) if n.is_i64() => {
                    ColumnData::Int64(vals.iter().map(|v| v.as_i64()).collect())
                }
                Some(serde_json::Value::Number(_)) => ColumnData::Float64(vals.iter().map(|v| v.as_f64()).collect()),
                _ => ColumnData::Str(vals.iter().map(|v| v.as_str().map(|s| s.to_string())).collect()),
            };
            columns.push(Column { name: key.clone(), data });
        }

        Ok(DataBlock { columns, num_rows: n })
    }
}

fn indexmap_like(records: &[serde_json::Value]) -> Vec<String> {
    let mut seen = std::collections::LinkedList::new();
    let mut set = std::collections::HashSet::new();
    for rec in records {
        if let Some(obj) = rec.as_object() {
            for k in obj.keys() {
                if set.insert(k.clone()) {
                    seen.push_back(k.clone());
                }
            }
        }
    }
    seen.into_iter().collect()
}

// ── NDJSON Writer ─────────────────────────────────────────────────────────────

pub struct NdJsonWriter;

impl NdJsonWriter {
    pub fn write_file(block: &DataBlock, path: impl AsRef<Path>) -> io::Result<()> {
        let file = File::create(path)?;
        let mut w = BufWriter::new(file);
        for line in Self::to_lines(block) {
            w.write_all(line.as_bytes())?;
            w.write_all(b"\n")?;
        }
        Ok(())
    }

    pub fn to_lines(block: &DataBlock) -> Vec<String> {
        (0..block.num_rows)
            .map(|i| {
                let obj: serde_json::Map<String, serde_json::Value> = block
                    .columns
                    .iter()
                    .map(|c| {
                        let val = match &c.data {
                            ColumnData::Int64(v) => v
                                .get(i)
                                .and_then(|x| *x)
                                .map(serde_json::Value::from)
                                .unwrap_or(serde_json::Value::Null),
                            ColumnData::Float64(v) => v
                                .get(i)
                                .and_then(|x| *x)
                                .map(|f| serde_json::json!(f))
                                .unwrap_or(serde_json::Value::Null),
                            ColumnData::Bool(v) => v
                                .get(i)
                                .and_then(|x| *x)
                                .map(serde_json::Value::Bool)
                                .unwrap_or(serde_json::Value::Null),
                            ColumnData::Str(v) => v
                                .get(i)
                                .and_then(|x| x.as_deref())
                                .map(|s| serde_json::Value::String(s.to_string()))
                                .unwrap_or(serde_json::Value::Null),
                            ColumnData::StrDict { codes, dict } => {
                                let c = codes.get(i).copied().unwrap_or(u32::MAX);
                                if c == u32::MAX {
                                    serde_json::Value::Null
                                } else {
                                    dict.get(c as usize)
                                        .map(|s| serde_json::Value::String(s.clone()))
                                        .unwrap_or(serde_json::Value::Null)
                                }
                            }
                        };
                        (c.name.clone(), val)
                    })
                    .collect();
                serde_json::to_string(&serde_json::Value::Object(obj)).unwrap_or_default()
            })
            .collect()
    }
}

// ── Re-export kore-store read/write for convenience ───────────────────────────
pub use kore_store::{KoreReader, KoreWriter};

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn simple_block() -> DataBlock {
        DataBlock::new(vec![
            Column::int64("id", vec![Some(1), Some(2), Some(3)]),
            Column::float64("val", vec![Some(1.5), Some(2.5), Some(3.5)]),
            Column::str_col("name", vec![Some("Alice".into()), Some("Bob".into()), Some("Carol".into())]),
        ])
        .unwrap()
    }

    #[test]
    fn ndjson_skips_non_utf8_lines_and_ends_on_read_errors() {
        let path = std::env::temp_dir().join(format!("kore_io_ndjson_{}.ndjson", std::process::id()));
        std::fs::write(&path, b"{\"a\":1}\n\xff\n\n{\"a\":2}\n").unwrap();
        assert_eq!(NdJsonReader::new(&path).read().unwrap().num_rows, 2);
        std::fs::remove_file(&path).unwrap();
        // a directory opens on Linux and then fails on every read
        assert!(NdJsonReader::new(std::env::temp_dir()).read().is_err());
    }

    #[test]
    fn test_csv_roundtrip() {
        let block = simple_block();
        let csv = CsvWriter::to_string(&block);
        assert!(csv.contains("id,val,name"));
        assert!(csv.contains("Alice"));
        // Write to temp file and read back
        let dir = std::env::temp_dir();
        let path = dir.join("kore_io_test.csv");
        std::fs::write(&path, &csv).unwrap();
        let block2 = CsvReader::new(&path).read().unwrap();
        assert_eq!(block2.num_rows, 3);
        assert_eq!(block2.columns.len(), 3);
    }

    #[test]
    fn test_csv_from_bytes_matches_file_read() {
        let csv = "id,score,name,flag\n1,3.5,Alice,true\n2,,Bob,false\n3,1.25,,true\n";
        let dir = std::env::temp_dir().join("kore_io_csv_bytes_test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("b.csv");
        std::fs::write(&path, csv).unwrap();
        let from_file = CsvReader::new(&path).read().unwrap();
        let from_bytes = CsvReader::from_bytes(csv.as_bytes()).unwrap();
        assert_eq!(from_file.num_rows, from_bytes.num_rows);
        assert_eq!(from_file.columns.len(), from_bytes.columns.len());
        for (a, b) in from_file.columns.iter().zip(&from_bytes.columns) {
            assert_eq!(a.name, b.name);
            assert_eq!(a.data, b.data);
        }
        let semi = CsvReader::new("unused").delimiter(b';').read_bytes(b"a;b\n1;x\n").unwrap();
        assert_eq!(semi.num_rows, 1);
        assert_eq!(semi.columns[1].name, "b");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn test_ndjson_roundtrip() {
        let block = simple_block();
        let lines = NdJsonWriter::to_lines(&block);
        assert_eq!(lines.len(), 3);
        assert!(lines[0].contains("Alice"));

        let dir = std::env::temp_dir();
        let path = dir.join("kore_io_test.ndjson");
        std::fs::write(&path, lines.join("\n")).unwrap();
        let block2 = NdJsonReader::new(&path).read().unwrap();
        assert_eq!(block2.num_rows, 3);
    }

    // ── Type fidelity (docs/TYPES_FIX.md, T1/T2) ──

    /// The probe: 1,500 rows, code alternating "01"/"23", kind = i except
    /// "XO" at row 1200 (past the 1,000-row sample).
    fn probe_csv() -> String {
        let mut s = String::from("id,code,kind,zero,half\n");
        for i in 0..1500 {
            let code = if i % 2 == 0 { "01" } else { "23" };
            let kind = if i == 1200 { "XO".to_string() } else { i.to_string() };
            s.push_str(&format!("{i},{code},{kind},0,0.5\n"));
        }
        s
    }

    fn check_probe(b: &DataBlock) {
        assert_eq!(b.num_rows, 1500);
        let col = |n: &str| &b.columns.iter().find(|c| c.name == n).unwrap().data;
        // T1: leading-zero codes stay text.
        let ColumnData::Str(code) = col("code") else { panic!("code should be Str") };
        assert_eq!(code[0].as_deref(), Some("01"));
        assert_eq!(code[1].as_deref(), Some("23"));
        assert_eq!(code.iter().filter(|v| v.as_deref() == Some("01")).count(), 750);
        // T2: late text is kept; other rows keep their values.
        let ColumnData::Str(kind) = col("kind") else { panic!("kind should be Str") };
        assert_eq!(kind[1200].as_deref(), Some("XO"));
        assert_eq!(kind[1199].as_deref(), Some("1199"));
        assert_eq!(kind.iter().filter(|v| v.is_none()).count(), 0);
        // "0" and "0.5" stay numeric; id stays Int64.
        assert!(matches!(col("id"), ColumnData::Int64(_)));
        assert!(matches!(col("zero"), ColumnData::Int64(v) if v[0] == Some(0)));
        assert!(matches!(col("half"), ColumnData::Float64(v) if v[0] == Some(0.5)));
    }

    #[test]
    fn test_types_leading_zero_and_late_text_file_and_bytes() {
        let csv = probe_csv();
        let dir = std::env::temp_dir().join("kore_io_types_fix");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("probe.csv");
        std::fs::write(&path, &csv).unwrap();
        let from_file = CsvReader::new(&path).read().unwrap();
        std::fs::remove_dir_all(&dir).ok();
        check_probe(&from_file);
        check_probe(&CsvReader::from_bytes(csv.as_bytes()).unwrap());
        check_probe(&CsvReader::new("unused").read_bytes(csv.as_bytes()).unwrap());
    }

    #[test]
    fn test_types_late_float_and_late_leading_zero() {
        // Int in the sample, a float later -> Float64 (not NULL).
        let mut s = String::from("v,z\n");
        for i in 0..1100 {
            s.push_str(&format!("{i},{i}\n"));
        }
        s.push_str("2.5,007\n");
        let b = CsvReader::from_bytes(s.as_bytes()).unwrap();
        assert_eq!(
            b.columns[0].data,
            ColumnData::Float64((0..1100).map(|i| Some(i as f64)).chain([Some(2.5)]).collect())
        );
        // A leading-zero code past the sample turns the column into text.
        let ColumnData::Str(z) = &b.columns[1].data else { panic!("z should be Str") };
        assert_eq!(z[1100].as_deref(), Some("007"));
        assert_eq!(z[5].as_deref(), Some("5"));
    }

    // ── CSV P0 (docs/CSV_P0.md) ──

    fn all_readers(csv: &str, tag: &str) -> Vec<DataBlock> {
        let dir = std::env::temp_dir().join(format!("kore_io_csvp0_{tag}"));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.csv");
        std::fs::write(&path, csv).unwrap();
        let from_file = CsvReader::new(&path).read().unwrap();
        std::fs::remove_dir_all(&dir).ok();
        vec![
            from_file,
            CsvReader::from_bytes(csv.as_bytes()).unwrap(),
            CsvReader::new("unused").read_bytes(csv.as_bytes()).unwrap(),
        ]
    }

    fn strs(b: &DataBlock, name: &str) -> Vec<Option<String>> {
        let c = b.columns.iter().find(|c| c.name == name).unwrap_or_else(|| panic!("no column {name}"));
        match &c.data {
            ColumnData::Str(_) | ColumnData::StrDict { .. } => c.data.dict_to_str_vec(),
            other => panic!("{name}: expected text, got {other:?}"),
        }
    }

    /// C1: quoted commas, quoted LF and CRLF line breaks, "" escapes.
    #[test]
    fn test_csv_p0_c1_rfc4180() {
        let csv = "id,name,note,tail\n\
                   1,\"Smith, Ann\",plain,t1\n\
                   2,\"two\nlines\",\"say \"\"hi\"\", ok\",t2\n\
                   3,x,\"a\r\nb\",t3\r\n\
                   4,\"\",\"\"\"\",t4\n";
        for b in all_readers(csv, "c1") {
            assert_eq!(b.num_rows, 4);
            // Quoted commas and line breaks do not shift the columns after them.
            assert_eq!(
                strs(&b, "tail"),
                vec![Some("t1".into()), Some("t2".into()), Some("t3".into()), Some("t4".into())]
            );
            assert!(
                matches!(&b.columns[0].data, ColumnData::Int64(v) if *v == vec![Some(1), Some(2), Some(3), Some(4)])
            );
            assert_eq!(
                strs(&b, "name"),
                vec![Some("Smith, Ann".into()), Some("two\nlines".into()), Some("x".into()), None]
            );
            assert_eq!(
                strs(&b, "note"),
                vec![Some("plain".into()), Some("say \"hi\", ok".into()), Some("a\r\nb".into()), Some("\"".into())]
            );
        }
        // Quoted header names, a delimiter other than comma inside quotes.
        let b = CsvReader::new("unused").delimiter(b';').read_bytes(b"\"a;b\";c\n\"1;2\";3\n").unwrap();
        assert_eq!(b.columns[0].name, "a;b");
        assert_eq!(strs(&b, "a;b"), vec![Some("1;2".into())]);
        // Quoted numbers are still numbers; no trailing newline at EOF.
        let b = CsvReader::from_bytes(b"n\n\"5\"\n\"7\"").unwrap();
        assert!(matches!(&b.columns[0].data, ColumnData::Int64(v) if *v == vec![Some(5), Some(7)]));
    }

    #[test]
    fn test_has_leading_zero() {
        for v in ["01", "00", "007", "-01", "+01", "00.5", "0123456789"] {
            assert!(has_leading_zero(v), "{v}");
        }
        for v in ["0", "0.5", "-0", "-0.5", "10", "1", "", "-", "0e5", "0x1", "abc"] {
            assert!(!has_leading_zero(v), "{v}");
        }
        assert_eq!(infer_type(&["0", "1", "10"]), InferredType::Int64);
        assert_eq!(infer_type(&["0.5", "0", "-0.25"]), InferredType::Float64);
        assert_eq!(infer_type(&["01", "2"]), InferredType::Str);
        assert_eq!(infer_type(&["true", "false"]), InferredType::Bool);
    }

    /// C3: empty (and quoted empty) is NULL in every type; `01, , 03` stays
    /// text; an all-empty column is an all-NULL text column.
    #[test]
    fn test_csv_p0_c3_empty_is_null() {
        let csv = "i,f,b,code,none\n5,1.5,true,01,\n,,,,\n\"\",\"\",\"\",\"\",\"\"\n7,2.5,false,03,\n";
        for b in all_readers(csv, "c3") {
            assert_eq!(b.num_rows, 4);
            assert_eq!(b.columns[0].data, ColumnData::Int64(vec![Some(5), None, None, Some(7)]));
            assert_eq!(b.columns[1].data, ColumnData::Float64(vec![Some(1.5), None, None, Some(2.5)]));
            assert_eq!(b.columns[2].data, ColumnData::Bool(vec![Some(true), None, None, Some(false)]));
            assert_eq!(strs(&b, "code"), vec![Some("01".into()), None, None, Some("03".into())]);
            assert_eq!(b.columns[4].data, ColumnData::Str(vec![None; 4]));
        }
        // Empty values after the sample do not change the type; a code with an
        // empty value after the sample still turns the column into text.
        let mut s = String::from("n,c\n");
        for i in 0..1100 {
            s.push_str(&format!("{i},{i}\n"));
        }
        s.push_str(",\n,01\n");
        let b = CsvReader::from_bytes(s.as_bytes()).unwrap();
        let ColumnData::Int64(n) = &b.columns[0].data else { panic!("n should be Int64") };
        assert_eq!((n[1099], n[1100], n[1101]), (Some(1099), None, None));
        assert_eq!(strs(&b, "c")[1100..].to_vec(), vec![None, Some("01".into())]);
        assert_eq!(strs(&b, "c")[7], Some("7".into()));
    }

    /// C2: short and long rows are counted and reported; strict rejects them.
    #[test]
    fn test_csv_p0_c2_malformed_rows_reported() {
        let csv = "a,b,c\n1,x,2.5\n2,y\n3,z,1.5,extra\n4,\"w, q\",0.5\n5\n";
        let r = CsvReader::new("unused");
        let (b, rep) = r.read_bytes_with_report(csv.as_bytes()).unwrap();
        assert_eq!(b.num_rows, 5);
        assert_eq!(rep.rows, 5);
        assert_eq!((rep.malformed_rows, rep.short_rows, rep.long_rows), (3, 2, 1));
        assert_eq!(
            rep.first_malformed,
            Some(MalformedRow { row: 2, line: 3, fields: 2, expected: 3, unterminated_quote: false })
        );
        // Default: short rows padded with NULL, extra fields dropped.
        assert_eq!(
            strs(&b, "b"),
            vec![Some("x".into()), Some("y".into()), Some("z".into()), Some("w, q".into()), None]
        );
        assert!(
            matches!(&b.columns[2].data, ColumnData::Float64(v) if *v == vec![Some(2.5), None, Some(1.5), Some(0.5), None])
        );
        // File path gives the same report.
        let dir = std::env::temp_dir().join("kore_io_csvp0_c2");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.csv");
        std::fs::write(&path, csv).unwrap();
        assert_eq!(CsvReader::new(&path).read_with_report().unwrap().1, rep);
        // Strict: the first bad row is an error naming it.
        let e = CsvReader::new(&path).strict(true).read().unwrap_err().to_string();
        std::fs::remove_dir_all(&dir).ok();
        assert!(e.contains("row 2") && e.contains("line 3") && e.contains("2 fields, expected 3"), "{e}");
        // A good file has an empty report, strict or not.
        let (_, ok) = CsvReader::new("u").strict(true).read_bytes_with_report(b"a,b\n1,\"x\ny\"\n").unwrap();
        assert_eq!(ok, CsvReport { rows: 1, ..Default::default() });
        // EOF inside quotes is malformed (and an error in strict mode).
        let (_, uq) = CsvReader::new("u").read_bytes_with_report(b"a,b\n1,\"open\n").unwrap();
        assert_eq!(uq.malformed_rows, 1);
        assert!(uq.first_malformed.unwrap().unterminated_quote);
        assert!(CsvReader::new("u").strict(true).read_bytes(b"a,b\n1,\"open\n").is_err());
    }
}
