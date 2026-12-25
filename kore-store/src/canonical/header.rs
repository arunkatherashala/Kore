//! The text part of the envelope: escaping (`# HeaderEscape: 1`), preview value formatting, and the
//! kore-3 header grammar (docs/spec/KORE-FORMAT.md, section 3). Everything here is byte-exact: the
//! Python writer produces the same bytes for the same table.

use kore_core::{ColumnData, DataBlock, KoreError};

fn bad(m: impl Into<String>) -> KoreError { KoreError::InvalidArgument(m.into()) }

pub const ESCAPE_LINE: &str = "# HeaderEscape: 1";
pub const TITLE_LINE: &str = "# KORE Format v3.0";
/// Preview rows are opt-in; an explicit request is capped here.
pub const MAX_PREVIEW_ROWS: usize = 100;

/// Unicode White_Space (the explicit list of the spec, section 3.4).
pub fn is_white_space(c: char) -> bool {
    matches!(c as u32,
        0x09..=0x0D | 0x20 | 0x85 | 0xA0 | 0x1680 | 0x2000..=0x200A | 0x2028 | 0x2029 | 0x202F | 0x205F | 0x3000)
}

fn must_escape(c: char, keep_space: bool) -> bool {
    let u = c as u32;
    if c == ' ' && keep_space { return false; }
    u < 0x20 || u == 0x7F || (0x80..=0x9F).contains(&u) || is_white_space(c)
        || matches!(c, '#' | '=' | '|' | '[' | ']')
}

fn escape(s: &str, keep_space: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        let u = c as u32;
        if c == '\\' {
            out.push_str("\\\\");
        } else if must_escape(c, keep_space) {
            if u < 0x100 { out.push_str(&format!("\\x{u:02x}")); }
            else if u < 0x10000 { out.push_str(&format!("\\u{u:04x}")); }
            else { out.push_str(&format!("\\U{u:08x}")); }
        } else {
            out.push(c);
        }
    }
    out
}

/// Escape a column name for a header line (no whitespace survives, so `#   <name> <DTYPE>` splits on
/// the single space).
pub fn escape_name(s: &str) -> String { escape(s, false) }

/// Escape a string value for a preview line (U+0020 stays literal).
pub fn escape_value(s: &str) -> String { escape(s, true) }

/// Inverse of `escape_name` / `escape_value`. `\N` (the preview null) is rejected here; preview lines
/// are informational and never decoded by readers.
pub fn unescape(s: &str) -> Result<String, KoreError> {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' { out.push(c); continue; }
        let (n, what) = match it.next() {
            Some('\\') => { out.push('\\'); continue; }
            Some('x') => (2, "\\x"),
            Some('u') => (4, "\\u"),
            Some('U') => (8, "\\U"),
            _ => return Err(bad("bad escape in kore-3 header")),
        };
        let hex: String = (&mut it).take(n).collect();
        if hex.len() != n || !hex.chars().all(|h| h.is_ascii_hexdigit()) {
            return Err(bad(format!("bad {what} escape in kore-3 header")));
        }
        let v = u32::from_str_radix(&hex, 16).unwrap();
        out.push(char::from_u32(v).ok_or_else(|| bad("escape is not a Unicode scalar value"))?);
    }
    Ok(out)
}

/// Shortest round-trip decimal of a float, laid out like Python's `repr` (fixed notation for decimal
/// exponents -4..=15, else `d.ddde+XX`), with `NaN`, `inf`, `-inf`.
pub fn format_f64(x: f64) -> String {
    if x.is_nan() { return "NaN".into(); }
    if x.is_infinite() { return if x > 0.0 { "inf".into() } else { "-inf".into() }; }
    if x == 0.0 { return if x.is_sign_negative() { "-0.0".into() } else { "0.0".into() }; }
    let s = format!("{x:e}");
    let (neg, rest) = match s.strip_prefix('-') { Some(r) => (true, r), None => (false, s.as_str()) };
    let (mant, exp) = rest.split_once('e').expect("{:e} has an exponent");
    let exp: i32 = exp.parse().expect("{:e} exponent");
    let digits: String = mant.chars().filter(|c| *c != '.').collect();
    let n = digits.len() as i32;
    let body = if (-4..16).contains(&exp) {
        if exp >= 0 {
            if n <= exp + 1 { format!("{digits}{}.0", "0".repeat((exp + 1 - n) as usize)) }
            else { format!("{}.{}", &digits[..(exp + 1) as usize], &digits[(exp + 1) as usize..]) }
        } else {
            format!("0.{}{digits}", "0".repeat((-exp - 1) as usize))
        }
    } else {
        let m = if n > 1 { format!("{}.{}", &digits[..1], &digits[1..]) } else { digits.clone() };
        format!("{m}e{}{:02}", if exp < 0 { '-' } else { '+' }, exp.abs())
    };
    if neg { format!("-{body}") } else { body }
}

pub fn dtype_name(d: &ColumnData) -> &'static str {
    match d {
        ColumnData::Int64(_) => "I64",
        ColumnData::Float64(_) => "F64",
        ColumnData::Bool(_) => "BOOL",
        ColumnData::Str(_) | ColumnData::StrDict { .. } => "STR",
    }
}

fn preview_value(d: &ColumnData, i: usize) -> String {
    match d {
        ColumnData::Int64(v) => v[i].map_or("\\N".into(), |x| x.to_string()),
        ColumnData::Float64(v) => v[i].map_or("\\N".into(), format_f64),
        ColumnData::Bool(v) => v[i].map_or("\\N".into(), |b| if b { "true".into() } else { "false".into() }),
        ColumnData::Str(v) => v[i].as_deref().map_or("\\N".into(), escape_value),
        ColumnData::StrDict { codes, dict } => {
            let c = codes[i];
            if c == kore_core::DICT_NULL { "\\N".into() } else { escape_value(&dict[c as usize]) }
        }
    }
}

/// `created` must be `YYYY-MM-DDTHH:MM:SSZ`.
pub fn valid_created(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 20 && b.iter().enumerate().all(|(i, &c)| match i {
        4 | 7 => c == b'-', 10 => c == b'T', 13 | 16 => c == b':', 19 => c == b'Z', _ => c.is_ascii_digit(),
    })
}

/// The kore-3 header text (every line ends with `\n`), section 3.2 of the spec.
pub fn build(block: &DataBlock, preview_rows: usize, created: Option<&str>) -> Result<String, KoreError> {
    let mut h = String::new();
    h.push_str(TITLE_LINE); h.push('\n');
    h.push_str("# Layout: kore-3\n");
    if let Some(c) = created {
        if !valid_created(c) { return Err(bad("created must be YYYY-MM-DDTHH:MM:SSZ")); }
        h.push_str("# Created: "); h.push_str(c); h.push('\n');
    }
    h.push_str(&format!("# Rows: {}  Columns: {}\n", block.num_rows, block.columns.len()));
    h.push_str("# Schema:\n");
    for c in &block.columns {
        h.push_str(&format!("#   {} {}\n", escape_name(&c.name), dtype_name(&c.data)));
    }
    h.push_str(ESCAPE_LINE); h.push('\n');
    let k = preview_rows.min(MAX_PREVIEW_ROWS).min(block.num_rows);
    if k > 0 {
        h.push_str(&format!("# Preview (first {k} rows):\n"));
        for i in 0..k {
            let parts: Vec<String> = block.columns.iter()
                .map(|c| format!("{}={}", escape_name(&c.name), preview_value(&c.data, i))).collect();
            h.push_str(&format!("#   [{}]\n", parts.join(" | ")));
        }
    }
    Ok(h)
}

/// What a kore-3 header declares (only the parts readers verify).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declared {
    pub rows: u64,
    pub columns: usize,
    pub schema: Vec<(String, String)>,
}

/// Parse and validate a kore-3 header text (the bytes between the offset line and the marker).
pub fn parse_kore3(text: &str) -> Result<Declared, KoreError> {
    if !text.ends_with('\n') { return Err(bad("kore-3 header must end with a newline")); }
    if text.contains('\r') || text.contains('\0') { return Err(bad("kore-3 header contains CR or NUL")); }
    let lines: Vec<&str> = text[..text.len() - 1].split('\n').collect();
    let mut rows_cols: Option<(u64, usize)> = None;
    let mut schema: Option<Vec<(String, String)>> = None;
    let mut escaped = false;
    let mut i = 0;
    while i < lines.len() {
        let l = lines[i];
        if !l.starts_with('#') { return Err(bad(format!("kore-3 header line {} does not start with '#'", i + 1))); }
        if let Some(rest) = l.strip_prefix("# Rows: ") {
            if rows_cols.is_some() { return Err(bad("duplicate '# Rows:' line")); }
            let (r, c) = rest.split_once("  Columns: ").ok_or_else(|| bad("bad '# Rows:' line"))?;
            let num = |s: &str| -> Option<u64> {
                if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) || (s.len() > 1 && s.starts_with('0')) { None }
                else { s.parse().ok() }
            };
            let (r, c) = (num(r).ok_or_else(|| bad("bad row count"))?, num(c).ok_or_else(|| bad("bad column count"))?);
            rows_cols = Some((r, c as usize));
        } else if l == "# Schema:" {
            if schema.is_some() { return Err(bad("duplicate '# Schema:' line")); }
            let mut s = vec![];
            while i + 1 < lines.len() && lines[i + 1].starts_with("#   ") && !lines[i + 1].starts_with("#   [") {
                i += 1;
                let (name, ty) = lines[i][4..].split_once(' ').ok_or_else(|| bad("bad schema line"))?;
                if !matches!(ty, "I64" | "F64" | "BOOL" | "STR") { return Err(bad(format!("unknown dtype '{ty}' in header"))); }
                s.push((name.to_string(), ty.to_string()));
            }
            schema = Some(s);
        } else if let Some(v) = l.strip_prefix("# HeaderEscape: ") {
            if v != "1" { return Err(bad(format!("unknown header escape version '{v}' (this reader knows 1): file written by a newer or foreign writer"))); }
            if escaped { return Err(bad("duplicate '# HeaderEscape:' line")); }
            escaped = true;
        }
        i += 1;
    }
    let (rows, columns) = rows_cols.ok_or_else(|| bad("kore-3 header has no '# Rows:' line"))?;
    let schema = schema.ok_or_else(|| bad("kore-3 header has no '# Schema:' line"))?;
    if !escaped { return Err(bad("kore-3 header has no '# HeaderEscape: 1' line")); }
    let schema = schema.into_iter().map(|(n, t)| Ok((unescape(&n)?, t))).collect::<Result<Vec<_>, KoreError>>()?;
    Ok(Declared { rows, columns, schema })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn float_repr_matches_python() {
        for (x, want) in [
            (1.0, "1.0"), (0.1, "0.1"), (-2.5, "-2.5"), (1e16, "1e+16"), (1234567890123456.0, "1234567890123456.0"),
            (0.0001, "0.0001"), (0.00001, "1e-05"), (1.5e-7, "1.5e-07"), (1e300, "1e+300"), (123.456, "123.456"),
            (f64::MAX, "1.7976931348623157e+308"), (5e-324, "5e-324"), (100.0, "100.0"), (-0.0, "-0.0"),
        ] {
            assert_eq!(format_f64(x), want, "{x}");
        }
    }

    #[test]
    fn escape_roundtrip() {
        for s in ["a b", "x\ny", "#", "[a]", "back\\slash", "\u{2028}", "é😀", "a=b|c", "\u{85}\u{9f}", ""] {
            assert_eq!(unescape(&escape_name(s)).unwrap(), s);
            assert_eq!(unescape(&escape_value(s)).unwrap(), s);
            assert!(!escape_name(s).chars().any(|c| c.is_whitespace() || c == '#'));
        }
        assert_eq!(escape_name("a b"), "a\\x20b");
        assert_eq!(escape_value("a b"), "a b");
        assert_eq!(escape_name("😀\u{2028}"), "😀\\u2028");
        assert!(unescape("\\q").is_err() && unescape("\\x4").is_err() && unescape("\\ud800").is_err());
    }
}
