//! Untrusted CSV / Parquet files of the watched folder, parsed under caps into a small typed table.
//!
//! Nothing here writes anything or runs anything from a file. Every problem is an `Err` with a reason (the file
//! is then recorded as refused), never a panic: the Parquet decoder additionally runs under `catch_unwind`.
//! Types: Int (i64), Dec2 (at most 2 decimals, kept as integer hundredths, so money sums are exact), Ts
//! (`YYYY-MM-DD hh:mm:ss`, `T` also accepted, or a Parquet timestamp; seconds), Str.

use kore_core::ColumnData;
use std::path::Path;

pub const MAX_COLS: usize = 64;
pub const MAX_LINE: usize = 64 * 1024;
pub const MAX_CELL: usize = 4096;
pub const MAX_NAME: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ty {
    Int,
    Dec2,
    Ts,
    Str,
}

impl Ty {
    pub fn name(self) -> &'static str {
        match self {
            Ty::Int => "int",
            Ty::Dec2 => "dec2",
            Ty::Ts => "ts",
            Ty::Str => "str",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Col {
    /// Int, Dec2 (hundredths) and Ts (seconds) values.
    Num(Vec<Option<i64>>),
    Str(Vec<Option<String>>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Table {
    pub names: Vec<String>,
    pub types: Vec<Ty>,
    pub cols: Vec<Col>,
    pub rows: usize,
}

impl Table {
    pub fn num(&self, c: usize, r: usize) -> Option<i64> {
        match &self.cols[c] {
            Col::Num(v) => v[r],
            Col::Str(_) => None,
        }
    }
    pub fn is_null(&self, c: usize, r: usize) -> bool {
        match &self.cols[c] {
            Col::Num(v) => v[r].is_none(),
            Col::Str(v) => v[r].is_none(),
        }
    }
    /// The cell as text for a category test (Int as decimal, Str as is).
    pub fn cat(&self, c: usize, r: usize) -> Option<String> {
        match (&self.cols[c], self.types[c]) {
            (Col::Num(v), Ty::Int) => v[r].map(|x| x.to_string()),
            (Col::Str(v), Ty::Str) => v[r].clone(),
            _ => None,
        }
    }
    pub fn col(&self, name: &str) -> Option<usize> {
        self.names.iter().position(|n| n == name)
    }
    /// The row as `name=value` text (Dec2 with two decimals, Ts as ISO text), cells capped at 64 bytes.
    pub fn row_text(&self, r: usize) -> String {
        let mut out = vec![];
        for c in 0..self.names.len() {
            let v = match (&self.cols[c], self.types[c]) {
                (Col::Num(v), Ty::Dec2) => v[r].map(dec2_text),
                (Col::Num(v), Ty::Ts) => v[r].map(ts_text),
                (Col::Num(v), _) => v[r].map(|x| x.to_string()),
                (Col::Str(v), _) => v[r].as_deref().map(|s| crate::safety::trunc(s, 64).to_string()),
            };
            out.push(format!("{}={}", self.names[c], v.unwrap_or_else(|| "NULL".into())));
        }
        out.join("; ")
    }
}

pub fn dec2_text(x: i64) -> String {
    let s = if x < 0 { "-" } else { "" };
    let a = x.unsigned_abs();
    format!("{s}{}.{:02}", a / 100, a % 100)
}

/// Days since 1970-01-01 of a civil date (proleptic Gregorian).
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub fn ts_text(t: i64) -> String {
    let (y, m, d) = crate::being::world_m3::source::civil(t.div_euclid(86_400));
    let s = t.rem_euclid(86_400);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// `YYYY-MM-DD hh:mm:ss` (or `T` between) to seconds; anything else is None.
pub fn parse_ts(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() != 19 || b[4] != b'-' || b[7] != b'-' || !(b[10] == b' ' || b[10] == b'T') || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let n = |a: usize, z: usize| -> Option<i64> { s.get(a..z)?.bytes().all(|c| c.is_ascii_digit()).then(|| s[a..z].parse().ok())? };
    let (y, mo, d, h, mi, se) = (n(0, 4)?, n(5, 7)?, n(8, 10)?, n(11, 13)?, n(14, 16)?, n(17, 19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 59 {
        return None;
    }
    Some(days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + se)
}

/// A decimal text with at most 2 decimals to hundredths (no float on the way). Returns (value, had a point).
pub fn parse_dec2(s: &str) -> Option<(i64, bool)> {
    let (neg, body) = match s.strip_prefix('-') {
        Some(b) => (true, b),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    let (ip, fp, point) = match body.split_once('.') {
        Some((i, f)) => (i, f, true),
        None => (body, "", false),
    };
    if (ip.is_empty() && fp.is_empty()) || ip.len() > 15 || fp.len() > 2 || !ip.bytes().all(|c| c.is_ascii_digit()) || !fp.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let i: i64 = if ip.is_empty() { 0 } else { ip.parse().ok()? };
    let f: i64 = match fp.len() {
        0 => 0,
        1 => fp.parse::<i64>().ok()? * 10,
        _ => fp.parse().ok()?,
    };
    let v = i.checked_mul(100)?.checked_add(f)?;
    Some((if neg { -v } else { v }, point))
}

fn check_names(names: &[String]) -> Result<(), String> {
    if names.is_empty() || names.len() > MAX_COLS {
        return Err(format!("{} columns; 1..={MAX_COLS} are allowed", names.len()));
    }
    for (i, n) in names.iter().enumerate() {
        if n.is_empty() || n.chars().count() > MAX_NAME || !n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ' ' || c == '-' || c == '.') {
            return Err(format!("column {i}: the name is not 1..={MAX_NAME} characters of [A-Za-z0-9_ .-]"));
        }
        if names[..i].contains(n) {
            return Err(format!("column {i}: the name {n} is repeated"));
        }
    }
    Ok(())
}

/// Infer the type of a text column and convert it.
fn text_column(cells: Vec<Option<String>>) -> (Ty, Col) {
    let vals = || cells.iter().flatten();
    if vals().all(|s| s.parse::<i64>().is_ok()) {
        return (Ty::Int, Col::Num(cells.iter().map(|c| c.as_deref().and_then(|s| s.parse().ok())).collect()));
    }
    if vals().all(|s| parse_dec2(s).is_some()) {
        return (Ty::Dec2, Col::Num(cells.iter().map(|c| c.as_deref().and_then(parse_dec2).map(|x| x.0)).collect()));
    }
    if vals().all(|s| parse_ts(s).is_some()) {
        return (Ty::Ts, Col::Num(cells.iter().map(|c| c.as_deref().and_then(parse_ts)).collect()));
    }
    (Ty::Str, Col::Str(cells))
}

/// Parse CSV bytes (header required, comma separated, RFC 4180 quotes).
pub fn parse_csv(bytes: &[u8], max_rows: usize) -> Result<Table, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "the file is not valid UTF-8".to_string())?;
    if let Some(l) = text.split('\n').find(|l| l.len() > MAX_LINE) {
        return Err(format!("a line is longer than {MAX_LINE} bytes ({} bytes)", l.len()));
    }
    let lines = text.bytes().filter(|&b| b == b'\n').count();
    if lines > max_rows.saturating_add(2) {
        return Err(format!("more than {max_rows} rows (live_max_rows_per_file)"));
    }
    let recs = crate::csvio::parse(text)?;
    let mut it = recs.into_iter();
    let names: Vec<String> = it.next().ok_or("the file is empty (no header)")?.into_iter().map(|s| s.trim().to_string()).collect();
    check_names(&names)?;
    let mut cells: Vec<Vec<Option<String>>> = vec![vec![]; names.len()];
    let mut rows = 0usize;
    for (i, rec) in it.enumerate() {
        if rec.len() != names.len() {
            return Err(format!("row {i}: {} fields, the header has {}", rec.len(), names.len()));
        }
        rows += 1;
        if rows > max_rows {
            return Err(format!("more than {max_rows} rows (live_max_rows_per_file)"));
        }
        for (c, f) in rec.into_iter().enumerate() {
            if f.len() > MAX_CELL {
                return Err(format!("row {i}, column {c}: a cell longer than {MAX_CELL} bytes"));
            }
            let t = f.trim();
            cells[c].push(if t.is_empty() { None } else { Some(t.to_string()) });
        }
    }
    let mut types = vec![];
    let mut cols = vec![];
    for c in cells {
        let (t, col) = text_column(c);
        types.push(t);
        cols.push(col);
    }
    Ok(Table { names, types, cols, rows })
}

fn ts_div(t: &str) -> Option<i64> {
    if t.contains("Nanosecond") {
        Some(1_000_000_000)
    } else if t.contains("Microsecond") {
        Some(1_000_000)
    } else if t.contains("Millisecond") {
        Some(1_000)
    } else if t.contains("Second") {
        Some(1)
    } else {
        None
    }
}

/// Parse a Parquet file under the row cap (the caller has checked its size and hash).
pub fn parse_parquet(path: &Path, max_rows: usize) -> Result<Table, String> {
    let p = path.to_path_buf();
    match std::panic::catch_unwind(move || parse_parquet_inner(&p, max_rows)) {
        Ok(r) => r,
        Err(_) => Err("the Parquet decoder failed on this file (caught; the file is refused)".into()),
    }
}

fn parse_parquet_inner(path: &Path, max_rows: usize) -> Result<Table, String> {
    let (n, fields) = kore_parquet::meta(path).map_err(|e| format!("the Parquet footer cannot be read: {e}"))?;
    if n < 0 || n as u64 > max_rows as u64 {
        return Err(format!("the file says {n} rows; at most {max_rows} may be read (live_max_rows_per_file)"));
    }
    let names: Vec<String> = fields.iter().map(|f| f.0.clone()).collect();
    check_names(&names)?;
    let mut divs = vec![0i64; names.len()];
    for (i, (_, t)) in fields.iter().enumerate() {
        if t.starts_with("Timestamp(") {
            divs[i] = ts_div(t).ok_or_else(|| format!("column {i}: unknown timestamp unit {t}"))?;
        }
    }
    let mut ints: Vec<Vec<Option<i64>>> = vec![vec![]; names.len()];
    let mut flts: Vec<Vec<Option<f64>>> = vec![vec![]; names.len()];
    let mut strs: Vec<Vec<Option<String>>> = vec![vec![]; names.len()];
    let mut kinds: Vec<u8> = vec![0; names.len()];
    let rows = kore_parquet::read_batches(path, max_rows, 65_536, |b| {
        if b.columns.len() != names.len() {
            return Err("a batch has a different column count".into());
        }
        for (ci, col) in b.columns.iter().enumerate() {
            match &col.data {
                ColumnData::Int64(v) => {
                    kinds[ci] = 1;
                    ints[ci].extend(v.iter().map(|x| match (x, divs[ci]) {
                        (Some(x), 0) => Some(*x),
                        (Some(x), d) => Some(x.div_euclid(d)),
                        (None, _) => None,
                    }));
                }
                ColumnData::Float64(v) => {
                    kinds[ci] = 2;
                    flts[ci].extend(v.iter().copied());
                }
                ColumnData::Str(v) => {
                    kinds[ci] = 3;
                    for s in v {
                        if s.as_ref().map_or(false, |s| s.len() > MAX_CELL) {
                            return Err(format!("column {ci}: a cell longer than {MAX_CELL} bytes"));
                        }
                        strs[ci].push(s.clone().filter(|s| !s.trim().is_empty()));
                    }
                }
                _ => return Err(format!("column {ci}: an unsupported type")),
            }
        }
        Ok(())
    })?;
    let mut types = vec![];
    let mut cols = vec![];
    for ci in 0..names.len() {
        match kinds[ci] {
            1 => {
                types.push(if divs[ci] != 0 { Ty::Ts } else { Ty::Int });
                cols.push(Col::Num(std::mem::take(&mut ints[ci])));
            }
            2 => {
                let v = std::mem::take(&mut flts[ci]);
                let cents: Option<Vec<Option<i64>>> = v
                    .iter()
                    .map(|x| match x {
                        None => Some(None),
                        Some(x) => {
                            let s = x * 100.0;
                            let r = s.round();
                            (s.is_finite() && (s - r).abs() < 1e-6 && r.abs() < 9.0e15).then_some(Some(r as i64))
                        }
                    })
                    .collect();
                match cents {
                    Some(c) => {
                        types.push(Ty::Dec2);
                        cols.push(Col::Num(c));
                    }
                    None => {
                        // more than 2 decimals: kept as text (no rule of the grammar uses it beyond not-null)
                        types.push(Ty::Str);
                        cols.push(Col::Str(v.iter().map(|x| x.map(|x| x.to_string())).collect()));
                    }
                }
            }
            3 => {
                let (t, c) = text_column(std::mem::take(&mut strs[ci]));
                types.push(t);
                cols.push(c);
            }
            _ => {
                // no batch (0 rows)
                types.push(Ty::Str);
                cols.push(Col::Str(vec![]));
            }
        }
    }
    Ok(Table { names, types, cols, rows })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_parse_exactly_and_garbage_is_refused_without_a_panic() {
        assert_eq!(parse_dec2("12.5"), Some((1250, true)));
        assert_eq!(parse_dec2("-0.07"), Some((-7, true)));
        assert_eq!(parse_dec2("3"), Some((300, false)));
        assert_eq!(parse_dec2("1.234"), None);
        assert_eq!(parse_dec2("."), None);
        assert_eq!(parse_dec2("1e5"), None);
        assert_eq!(parse_ts("2024-01-01 00:00:00"), Some(1_704_067_200));
        assert_eq!(ts_text(1_704_067_200), "2024-01-01 00:00:00");
        assert_eq!(parse_ts("2024-13-01 00:00:00"), None);
        let t = parse_csv(b"a,b,c,d\n1,2.50,2024-01-01 00:00:01,x\n,3,2024-01-02T00:00:00,\n", 10).unwrap();
        assert_eq!(t.types, vec![Ty::Int, Ty::Dec2, Ty::Ts, Ty::Str]);
        assert_eq!(t.num(1, 1), Some(300));
        assert!(t.is_null(0, 1) && t.is_null(3, 1));
        for bad in [&b""[..], b"\xff\xfe", b"a,a\n1,2\n", b"a,b\n1\n", b"a,\"b\n1,2\n", b"a;b\xc3\n"] {
            assert!(parse_csv(bad, 10).is_err(), "{bad:?}");
        }
        assert!(parse_csv(b"a\n1\n2\n3\n", 2).is_err());
        let long = format!("a\n{}\n", "1".repeat(MAX_LINE + 1));
        assert!(parse_csv(long.as_bytes(), 10).is_err());
        let wide = (0..65).map(|i| format!("c{i}")).collect::<Vec<_>>().join(",");
        assert!(parse_csv(wide.as_bytes(), 10).is_err());
        // garbage and truncated Parquet: an error, never a panic
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x.parquet");
        std::fs::write(&p, b"PAR1 garbage PAR1").unwrap();
        assert!(parse_parquet(&p, 10).is_err());
        let blk = kore_core::DataBlock::new(vec![kore_core::Column::int64("a", vec![Some(1), None, Some(3)]), kore_core::Column::float64("m", vec![Some(1.25), Some(-2.0), None])]).unwrap();
        kore_parquet::ParquetWriter::write_file(&blk, &p).unwrap();
        let t = parse_parquet(&p, 10).unwrap();
        assert_eq!((t.rows, t.types.clone()), (3, vec![Ty::Int, Ty::Dec2]));
        assert_eq!(t.num(1, 0), Some(125));
        assert!(parse_parquet(&p, 2).is_err());
        let full = std::fs::read(&p).unwrap();
        for cut in [4usize, full.len() / 2, full.len() - 3] {
            std::fs::write(&p, &full[..cut]).unwrap();
            assert!(parse_parquet(&p, 10).is_err(), "cut {cut}");
        }
        let mut flip = full.clone();
        for i in (8..flip.len() - 8).step_by(7) {
            flip[i] ^= 0x5a;
        }
        std::fs::write(&p, &flip).unwrap();
        let _ = parse_parquet(&p, 10); // either result, but no panic escapes
    }
}
