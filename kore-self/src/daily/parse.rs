//! Numeric fact extraction for the self loop tick (docs/DAILY_LOOP.md). No LLM: three line
//! shapes only. `key=N` test counters (passed / failed / ignored, also `N passed; M failed`),
//! `KORE x ms vs DuckDB y ms`, and markdown table rows (first cell = label, numeric cells =
//! `<label>.<column header>`). Dates: ISO date on the line, else the last one above, else the
//! file date.

#[derive(Debug, Clone, PartialEq)]
pub struct Fact {
    /// `<label>:<metric>` (normalised; the caller prefixes the file stem).
    pub key: String,
    /// Canonical number text (integers without a fraction).
    pub value: String,
    /// `YYYY-MM-DD` or "" when nothing dates it.
    pub date: String,
}

/// Lowercase, keep `[a-z0-9.]`, everything else becomes one `_`; trimmed of `_`.
pub fn norm(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() || c == '.' {
            out.push(c);
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    out.trim_matches('_').chars().take(60).collect()
}

fn canon(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

/// A cell that is a number, optionally with a unit (`12 ms`, `1,024`, `3.5x`, `**7**`).
pub fn number(cell: &str) -> Option<f64> {
    let t: String = cell.trim().trim_matches(|c| c == '*' || c == '`' || c == '_').chars().filter(|c| *c != ',').collect();
    let end = t.char_indices().find(|(i, c)| !(c.is_ascii_digit() || *c == '.' || (*c == '-' && *i == 0))).map(|(i, _)| i).unwrap_or(t.len());
    let (num, unit) = t.split_at(end);
    if num.is_empty() || !num.chars().any(|c| c.is_ascii_digit()) {
        return None;
    }
    let unit = unit.trim().to_ascii_lowercase();
    if !["", "ms", "s", "x", "%", "kb", "mb", "gb"].contains(&unit.as_str()) {
        return None;
    }
    num.parse::<f64>().ok().filter(|v| v.is_finite())
}

fn date_of(line: &str) -> Option<String> {
    crate::ingest_tools::find_iso(line).map(|t| t[..10].to_string())
}

fn cells(line: &str) -> Option<Vec<String>> {
    let t = line.trim();
    if !t.starts_with('|') {
        return None;
    }
    let inner = t.trim_start_matches('|').trim_end_matches('|');
    Some(inner.split('|').map(|c| c.trim().to_string()).collect())
}

fn is_separator(c: &[String]) -> bool {
    !c.is_empty() && c.iter().all(|x| !x.is_empty() && x.chars().all(|ch| ch == '-' || ch == ':') && x.contains('-'))
}

/// Number right after `word` (case-insensitive) in `low`, skipping spaces, `=` and `:`.
fn num_after(low: &str, word: &str) -> Option<f64> {
    let i = low.find(word)? + word.len();
    let rest = low[i..].trim_start_matches(|c: char| c == ' ' || c == '=' || c == ':');
    let tok: String = rest.chars().take_while(|c| c.is_ascii_digit() || *c == '.' || *c == ',').collect();
    number(&tok)
}

/// Number right before `word` (`796 passed`).
fn num_before(low: &str, word: &str) -> Option<f64> {
    let i = low.find(word)?;
    let head = low[..i].trim_end();
    let tok: String = head.chars().rev().take_while(|c| c.is_ascii_digit() || *c == ',').collect::<Vec<_>>().into_iter().rev().collect();
    number(&tok)
}

fn label_before(line: &str, idx: usize, fallback: &str) -> String {
    let l = norm(&line[..idx]);
    if l.is_empty() { fallback.to_string() } else { l }
}

/// All facts of one file, in line order; a key seen twice keeps its last value.
pub fn extract(content: &str, file_date: &str) -> Vec<Fact> {
    let body = content.strip_prefix('\u{feff}').unwrap_or(content);
    let mut out: Vec<Fact> = Vec::new();
    let mut last_date = String::new();
    let mut prev_row: Option<Vec<String>> = None;
    let mut header: Option<Vec<String>> = None;
    let push = |out: &mut Vec<Fact>, key: String, v: f64, date: &str| {
        if key.is_empty() {
            return;
        }
        out.retain(|f| f.key != key);
        out.push(Fact { key, value: canon(v), date: date.to_string() });
    };
    for line in body.lines() {
        let line_date = date_of(line);
        let date = line_date.clone().unwrap_or_else(|| if last_date.is_empty() { file_date.to_string() } else { last_date.clone() });
        let low = line.to_ascii_lowercase();
        // table rows
        match cells(line) {
            Some(c) if is_separator(&c) => {
                header = prev_row.take();
            }
            Some(c) => {
                if let Some(h) = &header {
                    if c.len() == h.len() && c.len() >= 2 {
                        let label = norm(&c[0]);
                        for j in 1..c.len() {
                            if let Some(v) = number(&c[j]) {
                                let col = norm(&h[j]);
                                if !label.is_empty() && !col.is_empty() {
                                    push(&mut out, format!("{label}:{col}"), v, &date);
                                }
                            }
                        }
                    }
                }
                prev_row = Some(c);
            }
            None => {
                prev_row = None;
                header = None;
            }
        }
        // test counters
        let mut first: Option<usize> = None;
        let mut counters: Vec<(&str, f64)> = Vec::new();
        for w in ["passed", "failed", "ignored"] {
            let kv = num_after(&low, &format!("{w}=")).or_else(|| num_after(&low, &format!("{w}:")));
            let v = kv.or_else(|| num_before(&low, w));
            if let Some(v) = v {
                let i = low.find(w).unwrap_or(0);
                // start of the counter text: the number before the word when written `N passed`
                let start = if kv.is_some() { i } else { low[..i].trim_end().trim_end_matches(|c: char| c.is_ascii_digit() || c == ',').len() };
                first = Some(first.map_or(start, |f: usize| f.min(start)));
                counters.push((w, v));
            }
        }
        if !counters.is_empty() && cells(line).is_none() {
            let mut idx = first.unwrap_or(0);
            // cargo prints `test result: ok. N passed`; the label is what comes before `test result`
            if let Some(t) = low.find("test result") {
                idx = idx.min(t);
            }
            let label = label_before(line, idx, "tests");
            for (w, v) in counters {
                push(&mut out, format!("{label}:{w}"), v, &date);
            }
        }
        // KORE x ms vs DuckDB y ms
        if let (Some(k), Some(d)) = (low.find("kore "), low.find("duckdb")) {
            if k < d {
                if let (Some(kv), Some(dv)) = (num_after(&low[k..], "kore"), num_after(&low[d..], "duckdb")) {
                    let label = label_before(line, k, "bench");
                    push(&mut out, format!("{label}:kore_ms"), kv, &date);
                    push(&mut out, format!("{label}:duckdb_ms"), dv, &date);
                }
            }
        }
        if let Some(d) = line_date {
            last_date = d;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_shapes() {
        let t = "# Bench 2026-12-01\n\n| query | kore ms | duckdb ms |\n|---|---:|---:|\n| q1 | 12 ms | 30 |\n| q2 | n/a | 4.5 |\n\nkore-self: passed=796 failed=0 ignored=13\nscan: KORE 5 ms vs DuckDB 9 ms\nall: test result: ok. 10 passed; 2 failed; 1 ignored\n";
        let f = extract(t, "");
        let get = |k: &str| f.iter().find(|x| x.key == k).map(|x| x.value.clone());
        assert_eq!(get("q1:kore_ms").as_deref(), Some("12"));
        assert_eq!(get("q1:duckdb_ms").as_deref(), Some("30"));
        assert_eq!(get("q2:duckdb_ms").as_deref(), Some("4.5"));
        assert_eq!(get("q2:kore_ms"), None);
        assert_eq!(get("kore_self:passed").as_deref(), Some("796"));
        assert_eq!(get("kore_self:ignored").as_deref(), Some("13"));
        assert_eq!(get("scan:kore_ms").as_deref(), Some("5"));
        assert_eq!(get("scan:duckdb_ms").as_deref(), Some("9"));
        assert_eq!(get("all:passed").as_deref(), Some("10"));
        assert_eq!(get("all:failed").as_deref(), Some("2"));
        assert!(f.iter().all(|x| x.date == "2026-12-01"), "{f:?}");
        assert_eq!(f.len(), 11, "{f:?}");
    }
}
