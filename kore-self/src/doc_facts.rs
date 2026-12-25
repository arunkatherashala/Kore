//! Markdown documents as dated facts (`self_ingest_folder` with `split: "doc_lines"`, docs/RECALL_R5.md).
//!
//! One unit per table row or text line, with document and section as context. Each unit is dated by the best evidence and
//! the evidence is recorded in a `date_basis:` tag: `line` (the line starts with a date or has a date cell), `section`
//! (its heading), `document` (front matter, dated title or file name), else `snapshot` (the caller's date for this state
//! of the files, e.g. the git commit date). A date that is only mentioned inside a line is not taken as its date.

use crate::ingest_tools::{find_iso, journal_date};

pub struct Unit {
    pub text: String,
    pub date: String,
    pub basis: &'static str,
}

fn is_sep(l: &str) -> bool {
    let t = l.trim();
    t.contains("--") && t.chars().all(|c| matches!(c, '|' | '-' | ':' | ' '))
}

fn split_row(l: &str) -> Vec<&str> {
    let t = l.trim();
    let t = t.strip_prefix('|').unwrap_or(t);
    t.strip_suffix('|').unwrap_or(t).split('|').map(str::trim).collect()
}

/// Date a text line states for itself: an ISO date at its start, after at most one word ("Run 2026-12-10, ...").
fn line_date(l: &str) -> Option<String> {
    let t = l.trim_start_matches(|c: char| !c.is_alphanumeric());
    let first = t.split_whitespace().next()?;
    find_iso(first).filter(|_| t.starts_with(|c: char| c.is_ascii_digit())).or_else(|| {
        let rest = t[first.len()..].trim_start_matches(|c: char| !c.is_alphanumeric());
        rest.split_whitespace().next().filter(|w| w.starts_with(|c: char| c.is_ascii_digit())).and_then(find_iso)
    })
}

/// Units of one document. `label` names it in every unit; `snapshot` is a normalised timestamp.
pub fn units(label: &str, file_name: &str, content: &str, snapshot: &str) -> Vec<Unit> {
    let lines: Vec<&str> = content.lines().collect();
    // front matter and title only: a dated section further down does not date the rest of the document
    let second = lines.iter().enumerate().filter(|(_, l)| l.starts_with('#')).nth(1).map_or(lines.len(), |x| x.0);
    let doc_date = journal_date(&lines[..second].join("\n"), file_name);
    let (mut heading, mut section): (&str, Option<String>) = ("", None);
    let mut header: Option<Vec<&str>> = None;
    let (mut fence, mut titled) = (false, false);
    let mut out = Vec::new();
    for (i, &l) in lines.iter().enumerate() {
        let t = l.trim();
        if t.starts_with("```") {
            fence = !fence;
            continue;
        }
        if fence || t.is_empty() || t.starts_with("<!--") {
            continue;
        }
        let level = l.chars().take_while(|&c| c == '#').count();
        if (1..=6).contains(&level) && l[level..].starts_with(' ') {
            heading = l[level..].trim();
            // the title dates the document, not a section
            section = if titled { find_iso(heading) } else { None };
            titled = true;
            header = None;
            continue;
        }
        let mut own = None;
        let body = if t.starts_with('|') {
            if is_sep(l) {
                continue;
            }
            let cells = split_row(l);
            match &header {
                None if lines.get(i + 1).map_or(false, |n| is_sep(n)) => {
                    header = Some(cells);
                    continue;
                }
                Some(h) if h.len() == cells.len() => {
                    own = h.iter().zip(&cells).find(|(h, _)| h.to_lowercase().contains("date")).and_then(|(_, c)| find_iso(c));
                    h.iter().zip(&cells).map(|(h, c)| format!("{h}: {c}")).collect::<Vec<_>>().join(" | ")
                }
                _ => t.to_string(),
            }
        } else {
            header = None;
            own = line_date(t);
            t.to_string()
        };
        if body.chars().count() < 12 {
            continue;
        }
        let (date, basis) = match (own, &section, &doc_date) {
            (Some(d), _, _) => (d, "line"),
            (_, Some(d), _) => (d.clone(), "section"),
            (_, _, Some(d)) => (d.clone(), "document"),
            _ => (snapshot.to_string(), "snapshot"),
        };
        out.push(Unit { text: format!("{label} :: {heading} :: {body}"), date, basis });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_by_line_section_document_then_snapshot() {
        let snap = "2026-12-20T00:00:00Z";
        let md = "# Notes\n\n| Query | ms |\n|---|---|\n| Q3 | 689 |\n\nRun 2026-12-10, commit abc on the machine\nFaster than the 2026-10-17 baseline run\n```\n| no | code |\n```\n## Round 4 (2026-12-13)\nThe guard passed on all queries\n";
        let u = units("A.md", "A.md", md, snap);
        let got: Vec<(&str, &str, &str)> = u.iter().map(|u| (u.text.as_str(), &u.date[..10], u.basis)).collect();
        assert_eq!(got, vec![
            ("A.md :: Notes :: Query: Q3 | ms: 689", "2026-12-20", "snapshot"),
            ("A.md :: Notes :: Run 2026-12-10, commit abc on the machine", "2026-12-10", "line"),
            ("A.md :: Notes :: Faster than the 2026-10-17 baseline run", "2026-12-20", "snapshot"),
            ("A.md :: Round 4 (2026-12-13) :: The guard passed on all queries", "2026-12-13", "section"),
        ]);
        let u = units("B.md", "B.md", "# Plain\nA line without any date at all\n", snap);
        assert_eq!((u[0].date.as_str(), u[0].basis), (snap, "snapshot"));
        let u = units("C.md", "C.md", "# Status 2026-10-04\nA line without any date at all\n## Later\nAnother line without a date\n", snap);
        assert!(u.iter().all(|u| &u.date[..10] == "2026-10-04" && u.basis == "document"));
    }
}
